//! Data transfer models for `bp-library` queries, scanning, and playlists.

use std::path::PathBuf;

use bp_engine::{SampleFormat, StreamSpec, TrackRef};
use serde::{Deserialize, Serialize};

/// A configured filesystem root directory monitored by the library scanner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryRootRow {
    pub id: i64,
    pub path: String,
    pub last_scan_at: Option<i64>,
    pub enabled: bool,
}

/// Cached album cover thumbnail metadata stored in `cover_art`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverArtRecord {
    pub hash: String,
    pub cache_rel_path: String,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
}

/// Album summary row for library browsing grids.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumSummary {
    pub id: i64,
    pub title: String,
    pub album_artist: Option<String>,
    pub release_year: Option<i32>,
    pub cover_hash: Option<String>,
    pub track_count: u64,
    pub total_duration_ms: u64,
}

/// Artist summary row for library browsing lists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistSummary {
    pub id: i64,
    pub name: String,
    pub album_count: u64,
    pub track_count: u64,
}

/// Indexed track metadata row (`tracks` joined with album/artist names).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackRow {
    pub id: i64,
    pub root_id: Option<i64>,
    pub file_path: String,
    pub album_id: Option<i64>,
    pub album_title: Option<String>,
    pub artist_id: Option<i64>,
    pub artist_name: Option<String>,
    pub album_artist: Option<String>,
    pub title: String,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub codec: String,
    pub sample_format: String,
    pub cue_sheet_id: Option<i64>,
    pub start_frame: u64,
    pub end_frame: Option<u64>,
    pub cover_hash: Option<String>,
    pub last_modified_ns: i64,
    pub file_size: u64,
}

impl TrackRow {
    /// Convert a persisted SQLite track row into an engine-playable [`TrackRef`].
    #[must_use]
    pub fn to_track_ref(&self) -> TrackRef {
        let id = u64::try_from(self.id).unwrap_or(0);
        let expected_spec = parse_sample_format(&self.sample_format).map(|fmt| {
            let mut spec = StreamSpec::new(self.sample_rate, fmt, self.channels);
            if self.bit_depth > 0 && self.bit_depth <= fmt.container_bits() {
                spec.valid_bits_per_sample = self.bit_depth;
            }
            spec
        });
        TrackRef {
            id,
            path: PathBuf::from(&self.file_path),
            start_frame: self.start_frame,
            end_frame: self.end_frame,
            title: Some(self.title.clone()),
            artist: self.artist_name.clone(),
            album: self.album_title.clone(),
            expected_spec,
        }
    }
}

/// Folder child summary returned by folder browser queries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderEntry {
    pub name: String,
    pub path: String,
    pub track_count: u64,
}

/// Combined subfolders + direct tracks under a browsed folder path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderListing {
    pub current_path: Option<String>,
    pub folders: Vec<FolderEntry>,
    pub tracks: Vec<TrackRow>,
}

/// User playlist summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistSummary {
    pub id: i64,
    pub name: String,
    pub track_count: u64,
    pub total_duration_ms: u64,
}

/// Ordered playlist entry paired with full track metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistTrackRow {
    pub position: i64,
    pub track: TrackRow,
}

/// Logged error encountered while indexing a file or CUE sheet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanErrorRow {
    pub id: i64,
    pub file_path: String,
    pub error_message: String,
    pub occurred_at: i64,
}

/// Live progress snapshot emitted by the background library scanner.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanProgress {
    pub roots_total: usize,
    pub files_discovered: usize,
    pub files_scanned: usize,
    pub files_updated: usize,
    pub files_skipped: usize,
    pub errors_count: usize,
    pub in_progress: bool,
    pub current_path: Option<String>,
}

/// High-level summary of the music library database and scanner state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibrarySnapshot {
    pub roots: Vec<LibraryRootRow>,
    pub total_tracks: u64,
    pub total_albums: u64,
    pub total_artists: u64,
    pub scan_progress: ScanProgress,
}

/// Input payload used to upsert an indexed audio track into SQLite.
#[derive(Clone, Debug)]
pub struct UpsertTrackInput {
    pub root_id: Option<i64>,
    pub file_path: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub release_year: Option<i32>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub codec: String,
    pub sample_format: SampleFormat,
    pub cue_sheet_id: Option<i64>,
    pub start_frame: u64,
    pub end_frame: Option<u64>,
    pub cover_hash: Option<String>,
    pub last_modified_ns: i64,
    pub file_size: u64,
}

/// Canonical string tag stored in `tracks.sample_format`.
#[must_use]
pub const fn sample_format_to_str(fmt: SampleFormat) -> &'static str {
    match fmt {
        SampleFormat::I16 => "I16",
        SampleFormat::I24P => "I24P",
        SampleFormat::I24In32 => "I24In32",
        SampleFormat::I32 => "I32",
        SampleFormat::F32 => "F32",
        SampleFormat::DoP24 => "DoP24",
        SampleFormat::DsdRaw => "DsdRaw",
    }
}

/// Parse persisted string back into [`SampleFormat`].
#[must_use]
pub fn parse_sample_format(s: &str) -> Option<SampleFormat> {
    match s {
        "I16" => Some(SampleFormat::I16),
        "I24P" => Some(SampleFormat::I24P),
        "I24In32" => Some(SampleFormat::I24In32),
        "I32" => Some(SampleFormat::I32),
        "F32" => Some(SampleFormat::F32),
        "DoP24" => Some(SampleFormat::DoP24),
        "DsdRaw" => Some(SampleFormat::DsdRaw),
        _ => None,
    }
}

