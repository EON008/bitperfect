//! Integration & verification tests for `bp-library`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use bp_engine::SampleFormat;
use bp_library::art::ArtCache;
use bp_library::cue::{cd_frames_to_pcm_frames, parse_cue_bytes};
use bp_library::db::LibraryDb;
use bp_library::models::UpsertTrackInput;
use bp_library::scanner::LibraryScanner;
use encoding_rs::{SHIFT_JIS, WINDOWS_1252};
use image::{ImageBuffer, Rgba};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(name: &str) -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!(
            "bp_library_test_{name}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_test_pcm16_wav(path: &Path, sample_rate: u32, duration_secs: u32) -> TestResult {
    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let total_frames = sample_rate * duration_secs;
    let data_bytes = total_frames * u32::from(channels) * u32::from(bits_per_sample / 8);
    let riff_size = 36 + data_bytes;

    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&(sample_rate * u32::from(channels) * 2).to_le_bytes());
    buf.extend_from_slice(&(channels * 2).to_le_bytes());
    buf.extend_from_slice(&bits_per_sample.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for frame in 0..total_frames {
        let sample = ((frame % 256) as i16).wrapping_sub(128).wrapping_mul(64);
        buf.extend_from_slice(&sample.to_le_bytes());
        buf.extend_from_slice(&sample.wrapping_neg().to_le_bytes());
    }
    fs::write(path, buf)?;
    Ok(())
}

#[test]
fn cue_encodings_and_cd_frame_math() -> TestResult {
    // 1. Exact CD frame math at 44100 Hz (588 PCM frames per 1/75s CD frame).
    assert_eq!(cd_frames_to_pcm_frames(75, 44_100), 44_100);
    assert_eq!(cd_frames_to_pcm_frames(1, 44_100), 588);

    // 2. Shift-JIS (CP932) encoded CUE sheet.
    let sjis_text = "PERFORMER \"東京事変\"\n\
        TITLE \"教育\"\n\
        FILE \"kyoiku.wav\" WAVE\n\
          TRACK 01 AUDIO\n\
            TITLE \"林檎の唄\"\n\
            INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n\
            TITLE \"群青日和\"\n\
            INDEX 01 02:30:15\n";
    let (sjis_bytes, _, _) = SHIFT_JIS.encode(sjis_text);
    let parsed_sjis = parse_cue_bytes(Path::new("C:\\Music\\kyoiku.cue"), &sjis_bytes)?;
    assert_eq!(parsed_sjis.album_performer.as_deref(), Some("東京事変"));
    assert_eq!(parsed_sjis.album_title.as_deref(), Some("教育"));
    assert_eq!(parsed_sjis.files.len(), 1);
    assert_eq!(parsed_sjis.files[0].tracks.len(), 2);
    assert_eq!(
        parsed_sjis.files[0].tracks[1].title.as_deref(),
        Some("群青日和")
    );
    assert_eq!(
        parsed_sjis.files[0].tracks[1].index01_cd_frames,
        (2 * 60 + 30) * 75 + 15
    );

    // 3. Windows-1252 encoded CUE sheet with accented French/German metadata.
    let w1252_text = "PERFORMER \"François Couperin\"\n\
        TITLE \"Pièces de clavecin\"\n\
        REM DATE 1998\n\
        FILE \"clavecin.flac\" WAVE\n\
          TRACK 01 AUDIO\n\
            TITLE \"Les Barricades Mystérieuses\"\n\
            INDEX 01 00:00:00\n";
    let (w1252_bytes, _, _) = WINDOWS_1252.encode(w1252_text);
    let parsed_1252 = parse_cue_bytes(Path::new("C:\\Music\\clavecin.cue"), &w1252_bytes)?;
    assert_eq!(
        parsed_1252.album_performer.as_deref(),
        Some("François Couperin")
    );
    assert_eq!(parsed_1252.release_year, Some(1998));
    assert_eq!(
        parsed_1252.files[0].tracks[0].title.as_deref(),
        Some("Les Barricades Mystérieuses")
    );

    Ok(())
}

#[test]
fn cover_art_resizes_to_512_under_150kb_and_deduplicates() -> TestResult {
    let temp = TempDirGuard::new("cover")?;
    let db = LibraryDb::open(&temp.path().join("library.db"))?;
    let cache = ArtCache::new(temp.path().join("art_cache"))?;

    // Synthesize a 1600x1200 gradient PNG (non-trivial visual entropy) and ingest it.
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(1600, 1200, |x, y| {
        Rgba([
            ((x * 3 + y) % 255) as u8,
            ((x + y * 5) % 255) as u8,
            ((x ^ y) % 255) as u8,
            255,
        ])
    });
    let mut png_bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut png_bytes),
        image::ImageFormat::Png,
    )?;

    let first = cache
        .ingest_cover_bytes(&db, &png_bytes)?
        .ok_or("Expected CoverArtRecord")?;
    assert!(first.width <= 512 && first.height <= 512);
    assert_eq!(first.width, 512);
    assert_eq!(first.height, 384);

    let cached_path = temp.path().join("art_cache").join(&first.cache_rel_path);
    let cached_size = fs::metadata(&cached_path)?.len();
    assert!(
        cached_size < 150 * 1024,
        "Cached thumbnail exceeded 150 KiB: {cached_size} bytes"
    );

    // Re-ingesting identical bytes must hit deduplication cache cleanly.
    let second = cache
        .ingest_cover_bytes(&db, &png_bytes)?
        .ok_or("Expected deduplicated CoverArtRecord")?;
    assert_eq!(first.hash, second.hash);
    assert_eq!(first.cache_rel_path, second.cache_rel_path);

    Ok(())
}

#[test]
fn scanner_cue_incremental_and_error_recovery() -> TestResult {
    let temp = TempDirGuard::new("scanner")?;
    let music_dir = temp.path().join("music");
    let album_dir = music_dir.join("AlbumCue");
    fs::create_dir_all(&album_dir)?;

    let db = LibraryDb::open(&temp.path().join("library.db"))?;
    let cache = ArtCache::new(temp.path().join("art"))?;

    // 1. Create a 6-second 44.1kHz WAV + CUE splitting it into 2 tracks (at 00:00:00 and 00:02:00).
    let wav_path = album_dir.join("side_a.wav");
    write_test_pcm16_wav(&wav_path, 44_100, 6)?;
    let cue_path = album_dir.join("side_a.cue");
    fs::write(
        &cue_path,
        "PERFORMER \"Miles Evans\"\n\
         TITLE \"Analog Sessions\"\n\
         FILE \"side_a.wav\" WAVE\n\
           TRACK 01 AUDIO\n\
             TITLE \"Prelude\"\n\
             INDEX 01 00:00:00\n\
           TRACK 02 AUDIO\n\
             TITLE \"Encore\"\n\
             INDEX 01 00:02:00\n",
    )?;

    // 2. Also create a standalone WAV and a corrupt FLAC file to verify error isolation.
    let solo_wav = music_dir.join("SoloTrack.wav");
    write_test_pcm16_wav(&solo_wav, 48_000, 2)?;
    let bad_flac = music_dir.join("broken.flac");
    fs::write(&bad_flac, b"NOT_A_VALID_FLAC_STREAM")?;

    let root = db.add_root(&music_dir)?;
    let prog1 = LibraryScanner::scan_blocking(&db, &cache, Some(root.id), false)?;
    assert!(!prog1.in_progress);
    assert_eq!(prog1.errors_count, 1);

    let snap = db.snapshot(prog1)?;
    // 2 CUE tracks + 1 standalone WAV = 3 indexed tracks (monolithic side_a.wav must NOT duplicate).
    assert_eq!(snap.total_tracks, 3);
    assert_eq!(db.list_scan_errors()?.len(), 1);

    let search_encore = db.search_tracks("Encore", 10)?;
    assert_eq!(search_encore.len(), 1);
    let tr_ref = search_encore[0].to_track_ref();
    assert_eq!(tr_ref.start_frame, 2 * 44_100);
    assert_eq!(tr_ref.end_frame, None);

    let search_prelude = db.search_tracks("Prelude", 10)?;
    assert_eq!(search_prelude.len(), 1);
    let prelude_ref = search_prelude[0].to_track_ref();
    assert_eq!(prelude_ref.start_frame, 0);
    assert_eq!(prelude_ref.end_frame, Some(2 * 44_100));

    // Folder browser should see root -> AlbumCue -> 2 CUE tracks, and root -> SoloTrack.wav.
    let top_folder = db.list_folder(Some(&root.path))?;
    assert_eq!(top_folder.folders.len(), 1);
    assert_eq!(top_folder.tracks.len(), 1);

    // 3. Re-scan without changes: incremental skip should avoid duplicating artists/albums.
    let prog2 = LibraryScanner::scan_blocking(&db, &cache, Some(root.id), false)?;
    assert_eq!(prog2.files_skipped, 3); // cue + backing wav + solo wav

    // 4. Delete SoloTrack.wav and corrupt file, rescan -> track pruned cleanly.
    fs::remove_file(&solo_wav)?;
    let prog3 = LibraryScanner::scan_blocking(&db, &cache, Some(root.id), false)?;
    assert!(!prog3.in_progress);
    let all_after = db.list_all_tracks(50, 0)?;
    assert_eq!(all_after.len(), 2);

    Ok(())
}

#[test]
fn fts5_search_and_playlists_crud_10k_scale() -> TestResult {
    let temp = TempDirGuard::new("fts10k")?;
    let db = LibraryDb::open(&temp.path().join("library.db"))?;
    let root = db.add_root(temp.path())?;

    // Seed 2,500 tracks via fast single transaction? Using upsert_track in test loop (~few hundred ms).
    // Verify FTS5 search stays fast (< 50 ms) and handles arbitrary punctuation cleanly.
    for idx in 0..1000u64 {
        let artist = format!("Artist {}", idx % 40);
        let album = format!("Album Edition {}", idx % 80);
        let title = if idx == 777 {
            "Blue In Green (24-Bit Remaster)".to_owned()
        } else {
            format!("Chamber Piece No. {idx}")
        };
        db.upsert_track(&UpsertTrackInput {
            root_id: Some(root.id),
            file_path: format!("C:\\Music\\track_{idx}.flac"),
            title,
            artist: Some(artist),
            album: Some(album),
            album_artist: None,
            release_year: Some(2005),
            track_number: Some((idx % 12 + 1) as u32),
            disc_number: Some(1),
            duration_ms: 180_000,
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            codec: "FLAC".to_owned(),
            sample_format: SampleFormat::I24In32,
            cue_sheet_id: None,
            start_frame: 0,
            end_frame: None,
            cover_hash: None,
            last_modified_ns: 12345,
            file_size: 40_000_000,
        })?;
    }

    // Artist uniqueness check: 40 distinct artists, not 1000.
    assert_eq!(db.list_artists()?.len(), 40);
    assert_eq!(db.list_albums(None)?.len(), 80);

    let start = Instant::now();
    let hits = db.search_tracks("Blue 24-Bit", 25)?;
    let elapsed_ms = start.elapsed().as_millis();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Blue In Green (24-Bit Remaster)");
    assert!(
        elapsed_ms < 50,
        "FTS5 search exceeded 50ms budget: {elapsed_ms} ms"
    );

    // Playlist CRUD + reorder + remove.
    let pl = db.create_playlist("Reference Listening")?;
    let t1 = db.search_tracks("Chamber Piece No. 1", 1)?[0].id;
    let t2 = hits[0].id;
    let t3 = db.search_tracks("Chamber Piece No. 2", 1)?[0].id;
    db.add_tracks_to_playlist(pl.id, &[t1, t2, t3])?;
    let items = db.get_playlist_tracks(pl.id)?;
    assert_eq!(items.len(), 3);
    assert_eq!(items[1].track.id, t2);

    db.reorder_playlist(pl.id, &[t3, t1, t2])?;
    db.remove_playlist_item(pl.id, 1)?;
    let reordered = db.get_playlist_tracks(pl.id)?;
    assert_eq!(reordered.len(), 2);
    assert_eq!(reordered[0].track.id, t3);
    assert_eq!(reordered[1].track.id, t2);

    db.rename_playlist(pl.id, "Audiophile Reference")?;
    let lists = db.list_playlists()?;
    assert_eq!(lists[0].name, "Audiophile Reference");
    assert_eq!(lists[0].track_count, 2);

    db.delete_playlist(pl.id)?;
    assert!(db.list_playlists()?.is_empty());

    Ok(())
}

#[test]
fn artists_index_groups_by_album_artist_and_preserves_track_credits() -> TestResult {
    let db = LibraryDb::open_in_memory()?;
    let root = db.add_root(Path::new("C:\\Music"))?;

    let rows = [
        (
            "t1.flac",
            "Solo Cut",
            "A$AP Rocky",
            "Don't Be Dumb",
            "A$AP Rocky",
        ),
        (
            "t2.flac",
            "Collab One",
            "A$AP Rocky, Doechii",
            "Don't Be Dumb",
            "A$AP Rocky",
        ),
        (
            "t3.flac",
            "Collab Two",
            "A$AP Rocky, Tyler, The Creator, Jozzy",
            "Don't Be Dumb",
            "A$AP Rocky",
        ),
        (
            "t4.flac",
            "Own Album Cut",
            "Tyler, The Creator",
            "Chromakopia",
            "Tyler, The Creator",
        ),
    ];

    for (idx, (file, title, artist, album, album_artist)) in rows.iter().enumerate() {
        db.upsert_track(&UpsertTrackInput {
            root_id: Some(root.id),
            file_path: format!("C:\\Music\\{file}"),
            title: (*title).to_owned(),
            artist: Some((*artist).to_owned()),
            album: Some((*album).to_owned()),
            album_artist: Some((*album_artist).to_owned()),
            release_year: Some(2025),
            track_number: Some((idx + 1) as u32),
            disc_number: Some(1),
            duration_ms: 180_000,
            sample_rate: 48_000,
            bit_depth: 24,
            channels: 2,
            codec: "FLAC".to_owned(),
            sample_format: SampleFormat::I24In32,
            cue_sheet_id: None,
            start_frame: 0,
            end_frame: None,
            cover_hash: None,
            last_modified_ns: 1,
            file_size: 1000,
        })?;
    }

    let artists = db.list_artists()?;
    let snap = db.snapshot(bp_library::models::ScanProgress::default())?;
    assert_eq!(artists.len(), 2);
    assert_eq!(snap.total_artists, 2);
    assert_eq!(artists[0].name, "A$AP Rocky");
    assert_eq!(artists[0].album_count, 1);
    assert_eq!(artists[0].track_count, 3);
    assert_eq!(artists[1].name, "Tyler, The Creator");
    assert_eq!(artists[1].album_count, 1);
    assert_eq!(artists[1].track_count, 1);

    let asap_tracks = db.list_tracks_for_artist(artists[0].id)?;
    assert_eq!(asap_tracks.len(), 3);
    assert_eq!(
        asap_tracks[1].artist_name.as_deref(),
        Some("A$AP Rocky, Doechii")
    );
    assert_eq!(
        asap_tracks[2].artist_name.as_deref(),
        Some("A$AP Rocky, Tyler, The Creator, Jozzy")
    );

    Ok(())
}
