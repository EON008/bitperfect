//! Asynchronous compressed-file RAM preload cache (ADR-006).
//!
//! Keeps compressed file reads off the Decode Thread so slow SMB/NAS shares or spinning HDDs
//! cannot stall decoding during `< 8 s` lookahead transitions. Keyed by canonical path so
//! single-file `.cue` album images share one `Arc<Vec<u8>>` across all virtual tracks.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Sender, bounded};

use crate::core::TransportMode;

/// Wrapper allowing `Arc<Vec<u8>>` inside `std::io::Cursor<SharedBytes>` as a Symphonia `MediaSource`.
#[derive(Clone, Debug)]
pub struct SharedBytes(pub Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

/// Result of resolving a track's source bytes through the compressed RAM cache.
#[derive(Clone, Debug)]
pub enum ResolvedMediaBytes {
    RamPreloaded(SharedBytes),
    DiskStreaming,
}

impl ResolvedMediaBytes {
    #[must_use]
    pub fn transport_mode(&self) -> TransportMode {
        match self {
            Self::RamPreloaded(_) => TransportMode::CompressedRamPreload,
            Self::DiskStreaming => TransportMode::DiskStreaming,
        }
    }
}

#[derive(Debug)]
enum PrefetchMsg {
    Preload { path: PathBuf, cap_bytes: u64 },
    UpdateCap(u64),
    Shutdown,
}

/// Bounded compressed-byte RAM cache backed by a dedicated low-priority Prefetch I/O thread.
pub struct CompressedPrefetchCache {
    cache: Arc<Mutex<CacheState>>,
    tx: Sender<PrefetchMsg>,
    handle: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct CacheState {
    entries: HashMap<PathBuf, Arc<Vec<u8>>>,
    lru_order: Vec<PathBuf>,
    total_bytes: u64,
}

impl CompressedPrefetchCache {
    /// Spawn the background Prefetch I/O thread with the given initial byte cap.
    #[must_use]
    pub fn new(initial_cap_bytes: u64) -> Self {
        let cache = Arc::new(Mutex::new(CacheState::default()));
        let cache_bg = Arc::clone(&cache);
        let (tx, rx) = bounded::<PrefetchMsg>(32);

        let handle = thread::Builder::new()
            .name("bp-prefetch".to_owned())
            .spawn(move || {
                let _ = initial_cap_bytes;
                while let Ok(msg) = rx.recv() {
                    match msg {
                        PrefetchMsg::Preload {
                            path,
                            cap_bytes: req_cap,
                        } => {
                            preload_if_eligible(&cache_bg, &path, req_cap);
                        }
                        PrefetchMsg::UpdateCap(new_cap) => {
                            if let Ok(mut guard) = cache_bg.lock() {
                                evict_to_budget(&mut guard, new_cap);
                            }
                        }
                        PrefetchMsg::Shutdown => break,
                    }
                }
            })
            .ok();

        Self { cache, tx, handle }
    }

    /// Queue an asynchronous preload of `path` (non-blocking).
    pub fn request_prefetch(&self, path: &Path, cap_bytes: u64) {
        if cap_bytes == 0 {
            return;
        }
        let key = normalize_cache_key(path);
        let _ = self.tx.try_send(PrefetchMsg::Preload {
            path: key,
            cap_bytes,
        });
    }

    /// Update the total compressed RAM budget (evicting oldest entries if exceeded).
    pub fn set_cap_bytes(&self, cap_bytes: u64) {
        let _ = self.tx.try_send(PrefetchMsg::UpdateCap(cap_bytes));
    }

    /// Synchronously check if compressed bytes are already cached in RAM, or fall back to
    /// `DiskStreaming` without stalling on disk reads (unless small file <= cap on explicit load).
    #[must_use]
    pub fn get_cached(&self, path: &Path) -> Option<SharedBytes> {
        let key = normalize_cache_key(path);
        let mut guard = self.cache.lock().ok()?;
        let bytes = guard.entries.get(&key).cloned()?;
        touch_lru(&mut guard.lru_order, &key);
        Some(SharedBytes(bytes))
    }

    /// Load synchronously into cache if within `cap_bytes` (used for initial track open when RAM
    /// preload is desired immediately), or return `DiskStreaming` when file exceeds `cap_bytes`.
    pub fn resolve_or_load(&self, path: &Path, cap_bytes: u64) -> ResolvedMediaBytes {
        if cap_bytes == 0 {
            return ResolvedMediaBytes::DiskStreaming;
        }
        let key = normalize_cache_key(path);
        if let Some(cached) = self.get_cached(&key) {
            return if (cached.0.len() as u64) <= cap_bytes {
                ResolvedMediaBytes::RamPreloaded(cached)
            } else {
                ResolvedMediaBytes::DiskStreaming
            };
        }
        if preload_if_eligible(&self.cache, &key, cap_bytes) {
            if let Some(cached) = self.get_cached(&key) {
                return ResolvedMediaBytes::RamPreloaded(cached);
            }
        }
        ResolvedMediaBytes::DiskStreaming
    }
}

impl Drop for CompressedPrefetchCache {
    fn drop(&mut self) {
        let _ = self.tx.send(PrefetchMsg::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn normalize_cache_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn preload_if_eligible(cache: &Mutex<CacheState>, key: &Path, cap_bytes: u64) -> bool {
    if cap_bytes == 0 {
        return false;
    }
    if let Ok(guard) = cache.lock() {
        if let Some(existing) = guard.entries.get(key) {
            return (existing.len() as u64) <= cap_bytes;
        }
    }

    let Ok(meta) = fs::metadata(key) else {
        return false;
    };
    let len = meta.len();
    if len == 0 || len > cap_bytes {
        return false;
    }

    let Ok(bytes) = read_file_exact(key, len) else {
        return false;
    };
    let actual_len = bytes.len() as u64;
    if actual_len > cap_bytes {
        return false;
    }

    let arc = Arc::new(bytes);
    if let Ok(mut guard) = cache.lock() {
        if !guard.entries.contains_key(key) {
            evict_to_budget(&mut guard, cap_bytes.saturating_sub(actual_len));
            guard.total_bytes = guard.total_bytes.saturating_add(actual_len);
            guard.entries.insert(key.to_path_buf(), arc);
            guard.lru_order.push(key.to_path_buf());
        }
        return true;
    }
    false
}

fn read_file_exact(path: &Path, expected_len: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let capacity = usize::try_from(expected_len).unwrap_or(0);
    let mut buf = Vec::with_capacity(capacity);
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

fn touch_lru(order: &mut Vec<PathBuf>, key: &Path) {
    if let Some(pos) = order.iter().position(|p| p == key) {
        let item = order.remove(pos);
        order.push(item);
    }
}

fn evict_to_budget(state: &mut CacheState, max_bytes: u64) {
    while state.total_bytes > max_bytes && !state.lru_order.is_empty() {
        let oldest = state.lru_order.remove(0);
        if let Some(removed) = state.entries.remove(&oldest) {
            state.total_bytes = state.total_bytes.saturating_sub(removed.len() as u64);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn shares_single_arc_for_same_canonical_file() {
        let dir = std::env::temp_dir().join(format!("bp_prefetch_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let file_path = dir.join("album_image.flac");
        {
            let mut f = File::create(&file_path).expect("create temp");
            f.write_all(b"fLaC_dummy_payload_123456").expect("write");
        }

        let cache = CompressedPrefetchCache::new(1024 * 1024);
        let r1 = cache.resolve_or_load(&file_path, 1024 * 1024);
        let r2 = cache.resolve_or_load(&file_path, 1024 * 1024);

        match (r1, r2) {
            (ResolvedMediaBytes::RamPreloaded(a), ResolvedMediaBytes::RamPreloaded(b)) => {
                assert!(
                    Arc::ptr_eq(&a.0, &b.0),
                    "CUE tracks must share one Arc<Vec<u8>>"
                );
            }
            _ => panic!("expected RamPreloaded"),
        }

        let over_cap = cache.resolve_or_load(&file_path, 4);
        assert!(matches!(over_cap, ResolvedMediaBytes::DiskStreaming));
        let _ = fs::remove_dir_all(&dir);
    }
}
