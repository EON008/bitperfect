//! Content-addressed cover artwork extraction, 512x512 JPEG resizing, and local disk cache.

use std::path::{Path, PathBuf};

use image::DynamicImage;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use sha2::{Digest, Sha256};

use crate::db::LibraryDb;
use crate::error::LibraryError;
use crate::models::CoverArtRecord;

const MAX_COVER_DIMENSION: u32 = 512;
const JPEG_THUMBNAIL_QUALITY: u8 = 85;
const FOLDER_ART_CANDIDATES: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
    "folder.jpg",
    "folder.jpeg",
    "folder.png",
    "front.jpg",
    "front.png",
    "artwork.jpg",
    "artwork.png",
];

/// Disk-backed content-addressed cover artwork cache.
#[derive(Clone, Debug)]
pub struct ArtCache {
    root_dir: PathBuf,
}

impl ArtCache {
    /// Initialize cache rooted at `root_dir` (creating the directory if missing).
    pub fn new(root_dir: impl Into<PathBuf>) -> Result<Self, LibraryError> {
        let root_dir = root_dir.into();
        std::fs::create_dir_all(&root_dir).map_err(|source| LibraryError::Io {
            path: Some(root_dir.clone()),
            source,
        })?;
        Ok(Self { root_dir })
    }

    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// Deduplicate by SHA-256, downscale to max `512x512`, and persist thumbnail + DB record.
    pub fn ingest_cover_bytes(
        &self,
        db: &LibraryDb,
        raw_bytes: &[u8],
    ) -> Result<Option<CoverArtRecord>, LibraryError> {
        if raw_bytes.is_empty() {
            return Ok(None);
        }

        let hash = sha256_hex(raw_bytes);
        if let Some(existing) = db.get_cover_art(&hash)? {
            let disk_path = self.root_dir.join(&existing.cache_rel_path);
            if disk_path.exists() {
                return Ok(Some(existing));
            }
        }

        let decoded = image::load_from_memory(raw_bytes)?;
        let resized = resize_to_fit(decoded, MAX_COVER_DIMENSION);
        let width = resized.width();
        let height = resized.height();

        let rgb = resized.into_rgb8();
        let mut encoded = Vec::with_capacity(64 * 1024);
        DynamicImage::ImageRgb8(rgb).write_with_encoder(JpegEncoder::new_with_quality(
            &mut encoded,
            JPEG_THUMBNAIL_QUALITY,
        ))?;

        let shard = &hash[..2];
        let rel_path = format!("{shard}/{hash}.jpg");
        let full_path = self.root_dir.join(&rel_path);
        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| LibraryError::Io {
                path: Some(parent.to_path_buf()),
                source,
            })?;
        }
        std::fs::write(&full_path, &encoded).map_err(|source| LibraryError::Io {
            path: Some(full_path),
            source,
        })?;

        let record = CoverArtRecord {
            hash,
            cache_rel_path: rel_path,
            width,
            height,
            mime_type: "image/jpeg".to_owned(),
        };
        db.upsert_cover_art(&record)?;
        Ok(Some(record))
    }

    /// Look up sibling folder cover images if a track lacks embedded cover art.
    #[must_use]
    pub fn find_folder_cover(audio_path: &Path) -> Option<PathBuf> {
        let dir = audio_path.parent()?;
        for name in FOLDER_ART_CANDIDATES {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let entries = std::fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let p = entry.path();
            let Some(file_name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if p.is_file()
                && FOLDER_ART_CANDIDATES
                    .iter()
                    .any(|cand| file_name.eq_ignore_ascii_case(cand))
            {
                return Some(p);
            }
        }
        None
    }

    /// Resolve a cover hash to its absolute file path and MIME type on disk.
    pub fn resolve_art_path(
        &self,
        db: &LibraryDb,
        hash: &str,
    ) -> Result<Option<(PathBuf, String)>, LibraryError> {
        let Some(rec) = db.get_cover_art(hash)? else {
            return Ok(None);
        };
        let path = self.root_dir.join(&rec.cache_rel_path);
        if path.is_file() {
            Ok(Some((path, rec.mime_type)))
        } else {
            Ok(None)
        }
    }
}

fn resize_to_fit(image: DynamicImage, max_dim: u32) -> DynamicImage {
    if image.width() <= max_dim && image.height() <= max_dim {
        image
    } else {
        image.resize(max_dim, max_dim, FilterType::Lanczos3)
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

