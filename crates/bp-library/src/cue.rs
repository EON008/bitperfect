//! `.cue` sheet parser with BOM/chardetng/encoding_rs detection and CD-frame offset calculation.

use std::path::{Path, PathBuf};

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{UTF_8, UTF_16BE, UTF_16LE};

use crate::error::LibraryError;
use crate::tags::normalize_windows_path;

/// CD audio index frames per second defined by Red Book standard.
const CUE_FRAMES_PER_SEC: u64 = 75;

/// Parsed CUE track entry prior to audio sample-rate frame conversion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCueTrack {
    pub track_number: u32,
    pub title: Option<String>,
    pub performer: Option<String>,
    pub index00_cd_frames: Option<u64>,
    pub index01_cd_frames: u64,
}

/// One `FILE "..."` block inside a `.cue` sheet with its resolved audio path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCueFileBlock {
    pub referenced_name: String,
    pub resolved_audio_path: PathBuf,
    pub tracks: Vec<ParsedCueTrack>,
}

/// Complete parsed `.cue` metadata and track timing map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCueSheet {
    pub cue_path: PathBuf,
    pub raw_charset: String,
    pub album_title: Option<String>,
    pub album_performer: Option<String>,
    pub release_year: Option<i32>,
    pub genre: Option<String>,
    pub files: Vec<ParsedCueFileBlock>,
}

/// Convert a `.cue` `MM:SS:FF` (75 fps) timestamp into exact PCM sample frames.
#[must_use]
pub fn cd_frames_to_pcm_frames(cd_frames: u64, sample_rate: u32) -> u64 {
    let numer = u128::from(cd_frames) * u128::from(sample_rate);
    u64::try_from(numer / u128::from(CUE_FRAMES_PER_SEC)).unwrap_or(u64::MAX)
}

/// Decode arbitrary raw `.cue` bytes using BOM check -> strict UTF-8 -> `chardetng` + `encoding_rs`.
#[must_use]
pub fn decode_cue_bytes(bytes: &[u8]) -> (String, String) {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let (cow, _, _) = UTF_8.decode(&bytes[3..]);
        return ("UTF-8-BOM".to_owned(), cow.into_owned());
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = UTF_16LE.decode(&bytes[2..]);
        return ("UTF-16LE".to_owned(), cow.into_owned());
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = UTF_16BE.decode(&bytes[2..]);
        return ("UTF-16BE".to_owned(), cow.into_owned());
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return ("UTF-8".to_owned(), utf8.to_owned());
    }

    let mut detector = EncodingDetector::new(Iso2022JpDetection::Allow);
    detector.feed(bytes, true);
    let encoding = detector.guess(None, Utf8Detection::Allow);
    let (cow, used_encoding, _) = encoding.decode(bytes);
    (used_encoding.name().to_owned(), cow.into_owned())
}

/// Read and parse a `.cue` sheet from disk, resolving its `FILE` audio targets.
pub fn parse_cue_file(cue_path: &Path) -> Result<ParsedCueSheet, LibraryError> {
    let bytes = std::fs::read(cue_path).map_err(|source| LibraryError::Io {
        path: Some(cue_path.to_path_buf()),
        source,
    })?;
    parse_cue_bytes(cue_path, &bytes)
}

/// Parse in-memory `.cue` bytes against a filesystem path context.
pub fn parse_cue_bytes(cue_path: &Path, bytes: &[u8]) -> Result<ParsedCueSheet, LibraryError> {
    let normalized_cue = normalize_windows_path(cue_path);
    let cue_dir = normalized_cue
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let (raw_charset, text) = decode_cue_bytes(bytes);

    let mut sheet = ParsedCueSheet {
        cue_path: normalized_cue.clone(),
        raw_charset,
        album_title: None,
        album_performer: None,
        release_year: None,
        genre: None,
        files: Vec::new(),
    };

    let mut current_file: Option<ParsedCueFileBlock> = None;
    let mut current_track: Option<PendingCueTrack> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((keyword_raw, rest)) = split_first_token(line) else {
            continue;
        };
        let keyword = keyword_raw.to_ascii_uppercase();
        match keyword.as_str() {
            "REM" => handle_rem_directive(&mut sheet, rest),
            "TITLE" => {
                let value = parse_quoted_or_rest(rest);
                if let Some(track) = current_track.as_mut() {
                    track.title = Some(value);
                } else {
                    sheet.album_title = Some(value);
                }
            }
            "PERFORMER" => {
                let value = parse_quoted_or_rest(rest);
                if let Some(track) = current_track.as_mut() {
                    track.performer = Some(value);
                } else {
                    sheet.album_performer = Some(value);
                }
            }
            "FILE" => {
                flush_track(&mut current_file, current_track.take())?;
                if let Some(block) = current_file.take() {
                    sheet.files.push(block);
                }
                let referenced_name =
                    parse_file_argument(rest).ok_or_else(|| LibraryError::Cue {
                        path: cue_path.to_path_buf(),
                        message: format!("Malformed FILE directive: {line}"),
                    })?;
                let resolved_audio_path = resolve_cue_target(&cue_dir, &referenced_name);
                current_file = Some(ParsedCueFileBlock {
                    referenced_name,
                    resolved_audio_path,
                    tracks: Vec::new(),
                });
            }
            "TRACK" => {
                flush_track(&mut current_file, current_track.take())?;
                let (num_str, _mode) =
                    split_first_token(rest).ok_or_else(|| LibraryError::Cue {
                        path: cue_path.to_path_buf(),
                        message: format!("Malformed TRACK directive: {line}"),
                    })?;
                let track_number = num_str.parse::<u32>().map_err(|_| LibraryError::Cue {
                    path: cue_path.to_path_buf(),
                    message: format!("Invalid TRACK number '{num_str}'"),
                })?;
                current_track = Some(PendingCueTrack {
                    track_number,
                    title: None,
                    performer: None,
                    index00_cd_frames: None,
                    index01_cd_frames: None,
                });
            }
            "INDEX" => {
                let Some(track) = current_track.as_mut() else {
                    continue;
                };
                let (idx_str, time_str) =
                    split_first_token(rest).ok_or_else(|| LibraryError::Cue {
                        path: cue_path.to_path_buf(),
                        message: format!("Malformed INDEX directive: {line}"),
                    })?;
                let idx_num = idx_str.parse::<u32>().map_err(|_| LibraryError::Cue {
                    path: cue_path.to_path_buf(),
                    message: format!("Invalid INDEX number '{idx_str}'"),
                })?;
                let cd_frames =
                    parse_mm_ss_ff(time_str.trim()).ok_or_else(|| LibraryError::Cue {
                        path: cue_path.to_path_buf(),
                        message: format!("Invalid CUE timestamp '{}'", time_str.trim()),
                    })?;
                match idx_num {
                    0 => track.index00_cd_frames = Some(cd_frames),
                    1 => track.index01_cd_frames = Some(cd_frames),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    flush_track(&mut current_file, current_track.take())?;
    if let Some(block) = current_file.take() {
        sheet.files.push(block);
    }

    if sheet.files.iter().all(|f| f.tracks.is_empty()) {
        return Err(LibraryError::Cue {
            path: cue_path.to_path_buf(),
            message: "CUE sheet contains no playable AUDIO tracks".to_owned(),
        });
    }

    Ok(sheet)
}

#[derive(Debug)]
struct PendingCueTrack {
    track_number: u32,
    title: Option<String>,
    performer: Option<String>,
    index00_cd_frames: Option<u64>,
    index01_cd_frames: Option<u64>,
}

fn flush_track(
    current_file: &mut Option<ParsedCueFileBlock>,
    pending: Option<PendingCueTrack>,
) -> Result<(), LibraryError> {
    let Some(track) = pending else {
        return Ok(());
    };
    let Some(file_block) = current_file.as_mut() else {
        return Ok(());
    };
    let Some(index01_cd_frames) = track.index01_cd_frames else {
        return Ok(());
    };
    file_block.tracks.push(ParsedCueTrack {
        track_number: track.track_number,
        title: track.title,
        performer: track.performer,
        index00_cd_frames: track.index00_cd_frames,
        index01_cd_frames,
    });
    Ok(())
}

fn handle_rem_directive(sheet: &mut ParsedCueSheet, rest: &str) {
    let Some((sub_raw, value_raw)) = split_first_token(rest.trim()) else {
        return;
    };
    match sub_raw.to_ascii_uppercase().as_str() {
        "DATE" => {
            let clean = parse_quoted_or_rest(value_raw);
            if let Some(year) = clean.get(..4).and_then(|s| s.parse::<i32>().ok()) {
                sheet.release_year = Some(year);
            } else if let Ok(year) = clean.parse::<i32>() {
                sheet.release_year = Some(year);
            }
        }
        "GENRE" => {
            let clean = parse_quoted_or_rest(value_raw);
            if !clean.is_empty() {
                sheet.genre = Some(clean);
            }
        }
        _ => {}
    }
}

fn split_first_token(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(char::is_whitespace) {
        Some(idx) => Some((&trimmed[..idx], trimmed[idx..].trim_start())),
        None => Some((trimmed, "")),
    }
}

fn parse_quoted_or_rest(s: &str) -> String {
    let trimmed = s.trim();
    if let Some(stripped) = trimmed.strip_prefix('"') {
        if let Some(end_quote) = stripped.rfind('"') {
            return stripped[..end_quote].trim().to_owned();
        }
        return stripped.trim().to_owned();
    }
    trimmed.to_owned()
}

fn parse_file_argument(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(rest[..end].to_owned());
    }
    split_first_token(trimmed).map(|(tok, _)| tok.to_owned())
}

fn parse_mm_ss_ff(s: &str) -> Option<u64> {
    let mut parts = s.split(':');
    let mm = parts.next()?.trim().parse::<u64>().ok()?;
    let ss = parts.next()?.trim().parse::<u64>().ok()?;
    let ff = parts.next()?.trim().parse::<u64>().ok()?;
    if parts.next().is_some() || ss >= 60 || ff >= CUE_FRAMES_PER_SEC {
        return None;
    }
    Some(((mm * 60 + ss) * CUE_FRAMES_PER_SEC) + ff)
}

fn resolve_cue_target(cue_dir: &Path, referenced_name: &str) -> PathBuf {
    let ref_path = Path::new(referenced_name);
    let direct = if ref_path.is_absolute() {
        ref_path.to_path_buf()
    } else {
        cue_dir.join(ref_path)
    };
    if direct.is_file() {
        return normalize_windows_path(&direct);
    }

    // Many audiophile CUE sheets declare `FILE "Album.wav" WAVE` while storing `Album.flac`.
    if let Some(stem) = ref_path.file_stem() {
        for ext in ["flac", "wav", "wv", "aiff", "aif", "m4a", "alac"] {
            let mut candidate = cue_dir.join(stem);
            candidate.set_extension(ext);
            if candidate.is_file() {
                return normalize_windows_path(&candidate);
            }
        }
    }

    normalize_windows_path(&direct)
}
