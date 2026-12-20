//! Audio metadata probing (`lofty` + Symphonia container verification) and Windows path normalization.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use bp_engine::decoder::AudioTrackReader;
use bp_engine::decoder::prefetch::ResolvedMediaBytes;
use bp_engine::{SampleFormat, TrackRef};
use lofty::file::TaggedFileExt;
use lofty::picture::PictureType;
use lofty::tag::{Accessor, ItemKey};

use crate::error::LibraryError;

/// Embedded cover artwork raw image bytes extracted from tags.
#[derive(Clone, Debug)]
pub struct ExtractedCover {
    pub data: Vec<u8>,
}

/// Combined audio stream properties and tag metadata extracted for an audio file.
#[derive(Clone, Debug)]
pub struct ProbedTrackMetadata {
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
    pub cover: Option<ExtractedCover>,
}

/// Supported audio extensions (case-insensitive) for library indexing.
pub const SUPPORTED_AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "wav", "wave", "aif", "aiff", "aifc", "m4a", "mp4", "alac", "mp3", "ogg", "opus",
    "aac", "wv", "dsf", "dff",
];

/// Returns `true` if `path` has a recognized audio file extension.
#[must_use]
pub fn is_supported_audio_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    SUPPORTED_AUDIO_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

/// Returns `true` if `path` has a `.cue` extension (case-insensitive).
#[must_use]
pub fn is_cue_extension(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
}

/// Normalize a path deterministically for Windows SQLite deduplication (`C:\...`, no `\\?\`).
#[must_use]
pub fn normalize_windows_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return strip_verbatim_prefix(&canonical);
    }
    normalize_lexically(&strip_verbatim_prefix(path))
}

/// String representation of [`normalize_windows_path`].
#[must_use]
pub fn normalize_path_str(path: &Path) -> String {
    normalize_windows_path(path).to_string_lossy().into_owned()
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

fn normalize_lexically(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Probe both exact Symphonia stream parameters and `lofty` metadata tags/cover art.
pub fn probe_audio_file(path: &Path) -> Result<ProbedTrackMetadata, LibraryError> {
    let track_ref = TrackRef::from_path(0, path);
    let reader = AudioTrackReader::open(&track_ref, ResolvedMediaBytes::DiskStreaming)?;
    let spec = reader.source_spec();
    let total_frames = reader.total_track_frames();
    let symphonia_duration_ms = if total_frames > 0 && spec.sample_rate > 0 {
        let millis = (u128::from(total_frames) * 1000) / u128::from(spec.sample_rate);
        u64::try_from(millis).unwrap_or(0)
    } else {
        0
    };
    let codec = reader.source_codec().to_owned();
    let bit_depth = reader.source_bits_per_sample();

    let fallback_title = path
        .file_stem()
        .and_then(OsStr::to_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Unknown Track")
        .to_owned();

    let tagged = lofty::read_from_path(path).ok();
    let (lofty_duration_ms, tag_fields) = match tagged.as_ref() {
        Some(tf) => {
            use lofty::file::AudioFile;
            let dur = u64::try_from(tf.properties().duration().as_millis()).unwrap_or(0);
            let fields = extract_tag_fields(tf, &fallback_title);
            (dur, fields)
        }
        None => (
            0,
            TagFields {
                title: fallback_title,
                artist: None,
                album: None,
                album_artist: None,
                release_year: None,
                track_number: None,
                disc_number: None,
                cover: None,
            },
        ),
    };

    let duration_ms = if symphonia_duration_ms > 0 {
        symphonia_duration_ms
    } else {
        lofty_duration_ms
    };

    Ok(ProbedTrackMetadata {
        title: tag_fields.title,
        artist: tag_fields.artist,
        album: tag_fields.album,
        album_artist: tag_fields.album_artist,
        release_year: tag_fields.release_year,
        track_number: tag_fields.track_number,
        disc_number: tag_fields.disc_number,
        duration_ms,
        sample_rate: spec.sample_rate,
        bit_depth,
        channels: spec.channels,
        codec,
        sample_format: spec.sample_format,
        cover: tag_fields.cover,
    })
}

struct TagFields {
    title: String,
    artist: Option<String>,
    album: Option<String>,
    album_artist: Option<String>,
    release_year: Option<i32>,
    track_number: Option<u32>,
    disc_number: Option<u32>,
    cover: Option<ExtractedCover>,
}

fn extract_tag_fields(tagged: &lofty::file::TaggedFile, fallback_title: &str) -> TagFields {
    let primary = tagged.primary_tag().or_else(|| tagged.first_tag());
    let Some(tag) = primary else {
        return TagFields {
            title: fallback_title.to_owned(),
            artist: None,
            album: None,
            album_artist: None,
            release_year: None,
            track_number: None,
            disc_number: None,
            cover: None,
        };
    };

    let title = tag
        .title()
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| fallback_title.to_owned());
    let artist = clean_opt_str(tag.artist().as_deref());
    let album = clean_opt_str(tag.album().as_deref());
    let album_artist =
        clean_opt_str(tag.get_string(ItemKey::AlbumArtist)).or_else(|| artist.clone());
    let release_year = tag
        .date()
        .map(|ts| i32::from(ts.year))
        .or_else(|| parse_year_str(tag.get_string(ItemKey::Year)))
        .or_else(|| parse_year_str(tag.get_string(ItemKey::RecordingDate)))
        .filter(|y| *y > 0);
    let track_number = tag.track();
    let disc_number = tag.disk();

    let cover = tag
        .pictures()
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| tag.pictures().first())
        .filter(|p| !p.data().is_empty())
        .map(|p| ExtractedCover {
            data: p.data().to_vec(),
        });

    TagFields {
        title,
        artist,
        album,
        album_artist,
        release_year,
        track_number,
        disc_number,
        cover,
    }
}

fn clean_opt_str(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_year_str(value: Option<&str>) -> Option<i32> {
    let raw = value?.trim();
    if raw.len() < 4 {
        return raw.parse::<i32>().ok();
    }
    raw.get(..4)?.parse::<i32>().ok()
}

/// Extract file modification timestamp in nanoseconds since UNIX epoch and byte length.
pub fn file_stat_meta(path: &Path) -> Result<(i64, u64), LibraryError> {
    let meta = std::fs::metadata(path).map_err(|source| LibraryError::Io {
        path: Some(path.to_path_buf()),
        source,
    })?;
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
        .unwrap_or(0);
    Ok((modified_ns, meta.len()))
}
