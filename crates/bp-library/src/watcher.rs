//! Debounced incremental filesystem watcher (`notify 9.0.1`) for library roots.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{RecvTimeoutError, Sender, unbounded};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::art::ArtCache;
use crate::db::LibraryDb;
use crate::error::LibraryError;
use crate::models::{LibraryRootRow, ScanProgress};
use crate::scanner::{collect_media_files, ingest_cue_sheet, ingest_standalone_audio};
use crate::tags::{is_cue_extension, is_supported_audio_extension, normalize_path_str};

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(500);

enum WatchControl {
    FsPaths(Vec<PathBuf>),
    SyncRoots(Vec<LibraryRootRow>),
    Shutdown,
}

/// Optional callback notified after the watcher commits incremental DB updates.
pub type WatcherChangeCallback = std::sync::Arc<dyn Fn() + Send + Sync>;

/// Live filesystem watcher keeping `LibraryDb` synced when files are added, changed, or deleted.
pub struct LibraryWatcher {
    ctrl_tx: Sender<WatchControl>,
    join: Option<JoinHandle<()>>,
}

impl LibraryWatcher {
    /// Start watching all currently enabled library roots cleanly on a background thread.
    pub fn spawn(
        db: LibraryDb,
        art_cache: ArtCache,
        on_change: Option<WatcherChangeCallback>,
    ) -> Result<Self, LibraryError> {
        let (ctrl_tx, ctrl_rx) = unbounded::<WatchControl>();
        let fs_tx = ctrl_tx.clone();

        let mut watcher: RecommendedWatcher =
            notify::recommended_watcher(move |res: notify::Result<Event>| {
                if let Ok(event) = res {
                    if !event.paths.is_empty() {
                        let _ = fs_tx.send(WatchControl::FsPaths(event.paths));
                    }
                }
            })?;

        let initial_roots = db.list_roots()?;
        let mut watched_roots: HashMap<String, i64> = HashMap::new();
        sync_watched_dirs(&mut watcher, &initial_roots, &mut watched_roots);

        let join = thread::Builder::new()
            .name("bp-lib-watcher".to_owned())
            .spawn(move || {
                let _keep_watcher_alive = watcher;
                let mut watcher_ref = _keep_watcher_alive;
                let mut pending_paths: HashSet<PathBuf> = HashSet::new();
                let mut deadline: Option<Instant> = None;

                loop {
                    let msg = match deadline {
                        Some(dl) => {
                            let wait = dl.saturating_duration_since(Instant::now());
                            match ctrl_rx.recv_timeout(wait) {
                                Ok(m) => Some(m),
                                Err(RecvTimeoutError::Timeout) => None,
                                Err(RecvTimeoutError::Disconnected) => break,
                            }
                        }
                        None => match ctrl_rx.recv() {
                            Ok(m) => Some(m),
                            Err(_) => break,
                        },
                    };

                    match msg {
                        Some(WatchControl::FsPaths(paths)) => {
                            for p in paths {
                                pending_paths.insert(p);
                            }
                            deadline = Some(Instant::now() + DEBOUNCE_WINDOW);
                        }
                        Some(WatchControl::SyncRoots(roots)) => {
                            sync_watched_dirs(&mut watcher_ref, &roots, &mut watched_roots);
                        }
                        Some(WatchControl::Shutdown) => break,
                        None => {
                            // Debounce timer fired: process accumulated unique paths.
                            let batch: Vec<PathBuf> = pending_paths.drain().collect();
                            deadline = None;
                            if process_changed_paths(&db, &art_cache, &watched_roots, &batch) {
                                if let Some(cb) = on_change.as_ref() {
                                    cb();
                                }
                            }
                        }
                    }
                }
            })
            .map_err(|source| LibraryError::Io { path: None, source })?;

        Ok(Self {
            ctrl_tx,
            join: Some(join),
        })
    }

    /// Update the set of watched filesystem roots after roots are added or removed.
    pub fn sync_roots(&self, roots: Vec<LibraryRootRow>) {
        let _ = self.ctrl_tx.send(WatchControl::SyncRoots(roots));
    }
}

impl Drop for LibraryWatcher {
    fn drop(&mut self) {
        let _ = self.ctrl_tx.send(WatchControl::Shutdown);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

fn sync_watched_dirs(
    watcher: &mut RecommendedWatcher,
    roots: &[LibraryRootRow],
    active: &mut HashMap<String, i64>,
) {
    let desired: HashMap<String, i64> = roots
        .iter()
        .filter(|r| r.enabled)
        .map(|r| (r.path.clone(), r.id))
        .collect();

    let to_unwatch: Vec<String> = active
        .keys()
        .filter(|p| !desired.contains_key(*p))
        .cloned()
        .collect();
    for path_str in to_unwatch {
        let _ = watcher.unwatch(Path::new(&path_str));
        active.remove(&path_str);
    }

    for (path_str, root_id) in desired {
        if let std::collections::hash_map::Entry::Vacant(entry) = active.entry(path_str) {
            let path = Path::new(entry.key());
            if path.is_dir() && watcher.watch(path, RecursiveMode::Recursive).is_ok() {
                entry.insert(root_id);
            }
        }
    }
}

fn process_changed_paths(
    db: &LibraryDb,
    art_cache: &ArtCache,
    watched_roots: &HashMap<String, i64>,
    paths: &[PathBuf],
) -> bool {
    let mut changed_any = false;

    for raw_path in paths {
        let norm_str = normalize_path_str(raw_path);
        let root_id = resolve_root_id(watched_roots, &norm_str);

        if !raw_path.exists() {
            if let Ok(deleted) = db.delete_by_path(&norm_str) {
                if deleted > 0 {
                    changed_any = true;
                }
            }
            continue;
        }

        if raw_path.is_dir() {
            let mut dummy_prog = ScanProgress::default();
            let discovered = collect_media_files(raw_path, db, &mut dummy_prog);
            for cue in discovered.cue_files {
                if ingest_cue_sheet(db, art_cache, root_id, &cue, false).is_ok() {
                    changed_any = true;
                }
            }
            for audio in discovered.audio_files {
                if matches!(
                    ingest_standalone_audio(db, art_cache, root_id, &audio, false),
                    Ok(true)
                ) {
                    changed_any = true;
                }
            }
            continue;
        }

        if raw_path.is_file() {
            if is_cue_extension(raw_path) {
                match ingest_cue_sheet(db, art_cache, root_id, raw_path, true) {
                    Ok(_) => changed_any = true,
                    Err(e) => {
                        let _ = db.record_scan_error(&norm_str, &e.to_string());
                    }
                }
            } else if is_supported_audio_extension(raw_path) {
                match ingest_standalone_audio(db, art_cache, root_id, raw_path, true) {
                    Ok(_) => changed_any = true,
                    Err(e) => {
                        let _ = db.record_scan_error(&norm_str, &e.to_string());
                    }
                }
            }
        }
    }

    changed_any
}

fn resolve_root_id(watched_roots: &HashMap<String, i64>, path_str: &str) -> Option<i64> {
    let lower = path_str.to_ascii_lowercase();
    watched_roots
        .iter()
        .filter(|(root_path, _)| {
            let r_lower = root_path.trim_end_matches(['\\', '/']).to_ascii_lowercase();
            lower == r_lower || lower.starts_with(&format!("{r_lower}\\"))
        })
        .max_by_key(|(root_path, _)| root_path.len())
        .map(|(_, id)| *id)
}
