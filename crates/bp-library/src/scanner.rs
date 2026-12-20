//! Background recursive library scanner with incremental `(mtime, size)` skipping and CUE support.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Sender, bounded};

use crate::art::ArtCache;
use crate::cue::{cd_frames_to_pcm_frames, parse_cue_file};
use crate::db::LibraryDb;
use crate::error::LibraryError;
use crate::models::{ScanProgress, UpsertTrackInput};
use crate::tags::{
    file_stat_meta, is_cue_extension, is_supported_audio_extension, normalize_path_str,
    probe_audio_file,
};

enum ScanCommand {
    ScanAll { force: bool },
    ScanRoot { root_id: i64, force: bool },
    Shutdown,
}

/// Optional progress listener invoked as scanning progresses.
pub type ScanProgressCallback = Arc<dyn Fn(&ScanProgress) + Send + Sync>;

/// Background thread handle driving recursive & incremental library scans.
pub struct LibraryScanner {
    tx: Sender<ScanCommand>,
    progress: Arc<RwLock<ScanProgress>>,
    cancel_current: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl LibraryScanner {
    /// Spawn the background scanner thread (`bp-scanner`).
    pub fn spawn(
        db: LibraryDb,
        art_cache: ArtCache,
        on_progress: Option<ScanProgressCallback>,
    ) -> Result<Self, LibraryError> {
        let (tx, rx) = bounded::<ScanCommand>(16);
        let progress = Arc::new(RwLock::new(ScanProgress::default()));
        let cancel_current = Arc::new(AtomicBool::new(false));

        let worker_progress = Arc::clone(&progress);
        let worker_cancel = Arc::clone(&cancel_current);

        let join = thread::Builder::new()
            .name("bp-scanner".to_owned())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        ScanCommand::ScanAll { force } => {
                            worker_cancel.store(false, Ordering::SeqCst);
                            let _ = run_scan_roots(
                                &db,
                                &art_cache,
                                &worker_progress,
                                &worker_cancel,
                                None,
                                force,
                                on_progress.as_ref(),
                            );
                        }
                        ScanCommand::ScanRoot { root_id, force } => {
                            worker_cancel.store(false, Ordering::SeqCst);
                            let _ = run_scan_roots(
                                &db,
                                &art_cache,
                                &worker_progress,
                                &worker_cancel,
                                Some(root_id),
                                force,
                                on_progress.as_ref(),
                            );
                        }
                        ScanCommand::Shutdown => break,
                    }
                }
            })
            .map_err(|source| LibraryError::Io { path: None, source })?;

        Ok(Self {
            tx,
            progress,
            cancel_current,
            join: Some(join),
        })
    }

    /// Queue a background scan of all enabled library roots.
    pub fn trigger_scan_all(&self, force: bool) -> Result<(), LibraryError> {
        self.tx
            .try_send(ScanCommand::ScanAll { force })
            .map_err(|_| LibraryError::InvalidInput("Scanner queue full or closed".to_owned()))
    }

    /// Queue a background scan of one specific root.
    pub fn trigger_scan_root(&self, root_id: i64, force: bool) -> Result<(), LibraryError> {
        self.tx
            .try_send(ScanCommand::ScanRoot { root_id, force })
            .map_err(|_| LibraryError::InvalidInput("Scanner queue full or closed".to_owned()))
    }

    /// Request cancellation of any active scan pass.
    pub fn cancel_active_scan(&self) {
        self.cancel_current.store(true, Ordering::SeqCst);
    }

    /// Snapshot current scan progress.
    #[must_use]
    pub fn current_progress(&self) -> ScanProgress {
        self.progress.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Perform a synchronous scan (primarily for CLI tools & deterministic integration tests).
    pub fn scan_blocking(
        db: &LibraryDb,
        art_cache: &ArtCache,
        only_root_id: Option<i64>,
        force: bool,
    ) -> Result<ScanProgress, LibraryError> {
        let progress = Arc::new(RwLock::new(ScanProgress::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        run_scan_roots(db, art_cache, &progress, &cancel, only_root_id, force, None)?;
        let final_state = progress.read().map(|g| g.clone()).unwrap_or_default();
        Ok(final_state)
    }
}

impl Drop for LibraryScanner {
    fn drop(&mut self) {
        self.cancel_current.store(true, Ordering::SeqCst);
        let _ = self.tx.try_send(ScanCommand::Shutdown);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

fn run_scan_roots(
    db: &LibraryDb,
    art_cache: &ArtCache,
    progress_lock: &Arc<RwLock<ScanProgress>>,
    cancel: &AtomicBool,
    only_root_id: Option<i64>,
    force: bool,
    on_progress: Option<&ScanProgressCallback>,
) -> Result<(), LibraryError> {
    let all_roots = db.list_roots()?;
    let target_roots: Vec<_> = all_roots
        .into_iter()
        .filter(|r| r.enabled && only_root_id.is_none_or(|id| r.id == id))
        .collect();

    let mut prog = ScanProgress {
        roots_total: target_roots.len(),
        in_progress: true,
        ..ScanProgress::default()
    };
    publish_progress(progress_lock, &prog, on_progress);

    for root in target_roots {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        let root_path = PathBuf::from(&root.path);
        if !root_path.is_dir() {
            let msg = format!("Library root directory is unavailable: {}", root.path);
            let _ = db.record_scan_error(&root.path, &msg);
            prog.errors_count += 1;
            publish_progress(progress_lock, &prog, on_progress);
            continue;
        }

        let discovered = collect_media_files(&root_path, db, &mut prog);
        prog.files_discovered += discovered.cue_files.len() + discovered.audio_files.len();
        publish_progress(progress_lock, &prog, on_progress);

        let mut seen_audio_paths = HashSet::new();
        let mut seen_cue_paths = HashSet::new();
        let mut cue_covered_audio = HashSet::new();

        // 1. Process CUE sheets first so split images suppress duplicate monolithic entries.
        for cue_path in discovered.cue_files {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            let cue_norm = normalize_path_str(&cue_path);
            seen_cue_paths.insert(cue_norm.clone());
            prog.current_path = Some(cue_norm.clone());

            match ingest_cue_sheet(db, art_cache, Some(root.id), &cue_path, force) {
                Ok(IngestOutcome::Updated { covered_audio }) => {
                    prog.files_updated += covered_audio.len().max(1);
                    for p in covered_audio {
                        cue_covered_audio.insert(p.clone());
                        seen_audio_paths.insert(p);
                    }
                }
                Ok(IngestOutcome::Skipped { covered_audio }) => {
                    prog.files_skipped += 1;
                    for p in covered_audio {
                        cue_covered_audio.insert(p.clone());
                        seen_audio_paths.insert(p);
                    }
                }
                Err(err) => {
                    prog.errors_count += 1;
                    let _ = db.record_scan_error(&cue_norm, &err.to_string());
                }
            }
            prog.files_scanned += 1;
            publish_progress(progress_lock, &prog, on_progress);
        }

        // 2. Process standalone audio files not already governed by a CUE sheet.
        for audio_path in discovered.audio_files {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            let norm = normalize_path_str(&audio_path);
            seen_audio_paths.insert(norm.clone());
            if cue_covered_audio.contains(&norm) {
                prog.files_scanned += 1;
                prog.files_skipped += 1;
                continue;
            }

            prog.current_path = Some(norm.clone());
            match ingest_standalone_audio(db, art_cache, Some(root.id), &audio_path, force) {
                Ok(true) => prog.files_updated += 1,
                Ok(false) => prog.files_skipped += 1,
                Err(err) => {
                    prog.errors_count += 1;
                    let _ = db.record_scan_error(&norm, &err.to_string());
                }
            }
            prog.files_scanned += 1;
            if prog.files_scanned % 25 == 0 {
                publish_progress(progress_lock, &prog, on_progress);
            }
        }

        if !cancel.load(Ordering::SeqCst) {
            let _ = db.prune_missing_under_root(root.id, &seen_audio_paths, &seen_cue_paths);
            let _ = db.touch_root_scanned(root.id);
        }
    }

    prog.in_progress = false;
    prog.current_path = None;
    publish_progress(progress_lock, &prog, on_progress);
    Ok(())
}

pub(crate) enum IngestOutcome {
    Updated { covered_audio: Vec<String> },
    Skipped { covered_audio: Vec<String> },
}

/// Ingest or skip a standalone audio file (`Ok(true)` if updated, `Ok(false)` if unchanged).
pub(crate) fn ingest_standalone_audio(
    db: &LibraryDb,
    art_cache: &ArtCache,
    root_id: Option<i64>,
    audio_path: &Path,
    force: bool,
) -> Result<bool, LibraryError> {
    let norm = normalize_path_str(audio_path);
    let (mtime_ns, file_size) = file_stat_meta(audio_path)?;
    if !force && db.lookup_standalone_file_stat(&norm)? == Some((mtime_ns, file_size)) {
        return Ok(false);
    }

    let meta = probe_audio_file(audio_path)?;
    let cover_hash = resolve_cover_hash(db, art_cache, audio_path, meta.cover.as_ref())?;

    let input = UpsertTrackInput {
        root_id,
        file_path: norm,
        title: meta.title,
        artist: meta.artist,
        album: meta.album,
        album_artist: meta.album_artist,
        release_year: meta.release_year,
        track_number: meta.track_number,
        disc_number: meta.disc_number,
        duration_ms: meta.duration_ms,
        sample_rate: meta.sample_rate,
        bit_depth: meta.bit_depth,
        channels: meta.channels,
        codec: meta.codec,
        sample_format: meta.sample_format,
        cue_sheet_id: None,
        start_frame: 0,
        end_frame: None,
        cover_hash,
        last_modified_ns: mtime_ns,
        file_size,
    };
    db.upsert_track(&input)?;
    Ok(true)
}

/// Parse and upsert all virtual tracks defined inside a `.cue` sheet.
pub(crate) fn ingest_cue_sheet(
    db: &LibraryDb,
    art_cache: &ArtCache,
    root_id: Option<i64>,
    cue_path: &Path,
    force: bool,
) -> Result<IngestOutcome, LibraryError> {
    let cue_norm = normalize_path_str(cue_path);
    let (cue_mtime_ns, _) = file_stat_meta(cue_path)?;
    let sheet = parse_cue_file(cue_path)?;

    let mut covered_audio = Vec::with_capacity(sheet.files.len());
    for block in &sheet.files {
        covered_audio.push(normalize_path_str(&block.resolved_audio_path));
    }

    if !force && db.lookup_cue_mtime(&cue_norm)? == Some(cue_mtime_ns) {
        // Also ensure every referenced target file still exists on disk and wasn't replaced.
        let mut all_targets_valid = true;
        for block in &sheet.files {
            if !block.resolved_audio_path.is_file() {
                all_targets_valid = false;
                break;
            }
        }
        if all_targets_valid {
            return Ok(IngestOutcome::Skipped { covered_audio });
        }
    }

    for block in &sheet.files {
        if !block.resolved_audio_path.is_file() {
            return Err(LibraryError::Cue {
                path: cue_path.to_path_buf(),
                message: format!(
                    "Referenced audio file missing: {}",
                    block.resolved_audio_path.display()
                ),
            });
        }

        let target_norm = normalize_path_str(&block.resolved_audio_path);
        let (audio_mtime_ns, audio_size) = file_stat_meta(&block.resolved_audio_path)?;
        let audio_meta = probe_audio_file(&block.resolved_audio_path)?;
        let cover_hash = resolve_cover_hash(
            db,
            art_cache,
            &block.resolved_audio_path,
            audio_meta.cover.as_ref(),
        )?;

        let total_audio_frames = if audio_meta.sample_rate > 0 {
            let num = u128::from(audio_meta.duration_ms) * u128::from(audio_meta.sample_rate);
            u64::try_from(num / 1000).unwrap_or(0)
        } else {
            0
        };

        let mut upserts = Vec::with_capacity(block.tracks.len());
        for (idx, cue_track) in block.tracks.iter().enumerate() {
            let start_frame =
                cd_frames_to_pcm_frames(cue_track.index01_cd_frames, audio_meta.sample_rate);
            let end_frame = block.tracks.get(idx + 1).map(|next_t| {
                cd_frames_to_pcm_frames(next_t.index01_cd_frames, audio_meta.sample_rate)
                    .max(start_frame)
            });

            let duration_ms = if audio_meta.sample_rate > 0 {
                let slice_frames = match end_frame {
                    Some(ef) => ef.saturating_sub(start_frame),
                    None => total_audio_frames.saturating_sub(start_frame),
                };
                u64::try_from(
                    (u128::from(slice_frames) * 1000) / u128::from(audio_meta.sample_rate),
                )
                .unwrap_or(0)
            } else {
                0
            };

            let title = cue_track
                .title
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Track {:02}", cue_track.track_number));
            let artist = cue_track
                .performer
                .clone()
                .or_else(|| sheet.album_performer.clone())
                .or_else(|| audio_meta.artist.clone());
            let album = sheet
                .album_title
                .clone()
                .or_else(|| audio_meta.album.clone());
            let album_artist = sheet
                .album_performer
                .clone()
                .or_else(|| audio_meta.album_artist.clone())
                .or_else(|| artist.clone());
            let release_year = sheet.release_year.or(audio_meta.release_year);

            upserts.push(UpsertTrackInput {
                root_id,
                file_path: target_norm.clone(),
                title,
                artist,
                album,
                album_artist,
                release_year,
                track_number: Some(cue_track.track_number),
                disc_number: Some(1),
                duration_ms,
                sample_rate: audio_meta.sample_rate,
                bit_depth: audio_meta.bit_depth,
                channels: audio_meta.channels,
                codec: audio_meta.codec.clone(),
                sample_format: audio_meta.sample_format,
                cue_sheet_id: None,
                start_frame,
                end_frame,
                cover_hash: cover_hash.clone(),
                last_modified_ns: audio_mtime_ns,
                file_size: audio_size,
            });
        }

        db.upsert_cue_tracks(
            &cue_norm,
            &target_norm,
            &sheet.raw_charset,
            cue_mtime_ns,
            &upserts,
        )?;
    }

    Ok(IngestOutcome::Updated { covered_audio })
}

fn resolve_cover_hash(
    db: &LibraryDb,
    art_cache: &ArtCache,
    audio_path: &Path,
    embedded: Option<&crate::tags::ExtractedCover>,
) -> Result<Option<String>, LibraryError> {
    if let Some(emb) = embedded {
        if let Some(rec) = art_cache.ingest_cover_bytes(db, &emb.data)? {
            return Ok(Some(rec.hash));
        }
    }
    if let Some(folder_art) = ArtCache::find_folder_cover(audio_path) {
        if let Ok(bytes) = std::fs::read(&folder_art) {
            if let Ok(Some(rec)) = art_cache.ingest_cover_bytes(db, &bytes) {
                return Ok(Some(rec.hash));
            }
        }
    }
    Ok(None)
}

pub(crate) struct DiscoveredFiles {
    pub cue_files: Vec<PathBuf>,
    pub audio_files: Vec<PathBuf>,
}

pub(crate) fn collect_media_files(
    root_dir: &Path,
    db: &LibraryDb,
    prog: &mut ScanProgress,
) -> DiscoveredFiles {
    let mut cue_files = Vec::new();
    let mut audio_files = Vec::new();
    let mut stack = vec![root_dir.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(err) => {
                prog.errors_count += 1;
                let _ = db.record_scan_error(&normalize_path_str(&dir), &err.to_string());
                continue;
            }
        };

        for entry_res in entries {
            let entry = match entry_res {
                Ok(e) => e,
                Err(_) => continue,
            };
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                if is_cue_extension(&path) {
                    cue_files.push(path);
                } else if is_supported_audio_extension(&path) {
                    audio_files.push(path);
                }
            }
        }
    }

    cue_files.sort();
    audio_files.sort();
    DiscoveredFiles {
        cue_files,
        audio_files,
    }
}

fn publish_progress(
    lock: &Arc<RwLock<ScanProgress>>,
    prog: &ScanProgress,
    cb: Option<&ScanProgressCallback>,
) {
    if let Ok(mut guard) = lock.write() {
        *guard = prog.clone();
    }
    if let Some(callback) = cb {
        callback(prog);
    }
}
