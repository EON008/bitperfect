//! Shared Tauri application state, settings persistence, and UI queue view models.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bp_engine::{
    AudioEngine, EngineConfig, EngineHandle, LatencyTier, OutputPolicy, SampleFormat, StreamSpec,
    TrackRef,
};
use bp_library::LibraryManager;
use bp_library::models::TrackRow;
use serde::{Deserialize, Serialize};

use crate::win32::{PowerLock, SmtcController};

pub const CURRENT_SETTINGS_VERSION: u32 = 1;

/// Persisted desktop configuration stored in `%LOCALAPPDATA%\bitperfect\settings.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    #[serde(default)]
    pub settings_version: u32,
    pub selected_device_id: Option<String>,
    pub output_policy: OutputPolicy,
    pub latency_tier: LatencyTier,
    pub clock_lock_silence_ms: u32,
    pub ram_preload_cap_bytes: u64,
    pub pause_release_delay_ms: Option<u64>,
    pub pure_audio_mode: bool,
    pub hardware_volume_db: f32,
}

impl Default for AppSettings {
    fn default() -> Self {
        let engine_defaults = EngineConfig::default();
        let mut policy = engine_defaults.output_policy;
        // Try Bit-Perfect Exclusive/ASIO first, then automatically fall back when an endpoint
        // or track requires Windows Shared / channel / rate / DSD adaptation.
        policy.allow_shared_fallback = true;
        Self {
            settings_version: CURRENT_SETTINGS_VERSION,
            selected_device_id: None,
            output_policy: policy,
            latency_tier: engine_defaults.latency_tier,
            clock_lock_silence_ms: engine_defaults.clock_lock_silence_ms,
            ram_preload_cap_bytes: engine_defaults.ram_preload_cap_bytes,
            pause_release_delay_ms: engine_defaults.pause_release_delay_ms,
            pure_audio_mode: false,
            hardware_volume_db: 0.0,
        }
    }
}

impl AppSettings {
    /// Convert desktop settings into `bp-engine` [`EngineConfig`].
    #[must_use]
    pub fn to_engine_config(&self) -> EngineConfig {
        let mut policy = self.output_policy.clone();
        policy.hardware_volume_db = self.hardware_volume_db.clamp(-96.0, 0.0);
        EngineConfig {
            clock_lock_silence_ms: self.clock_lock_silence_ms.min(500),
            ram_preload_cap_bytes: self.ram_preload_cap_bytes.max(16 * 1024 * 1024),
            pause_release_delay_ms: self.pause_release_delay_ms,
            latency_tier: self.latency_tier,
            output_policy: policy,
        }
    }

    /// Load settings from JSON file, falling back cleanly to defaults if absent or invalid.
    #[must_use]
    pub fn load_or_default(path: &Path) -> Self {
        let mut cfg = std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default();
        if cfg.settings_version < CURRENT_SETTINGS_VERSION {
            cfg.output_policy.allow_shared_fallback = true;
            cfg.settings_version = CURRENT_SETTINGS_VERSION;
        }
        cfg
    }

    /// Persist settings atomically to `path`.
    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Rich metadata associated with one entry in the active engine queue.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueueItemView {
    pub uid: u64,
    pub db_track_id: Option<i64>,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub file_path: String,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub codec: String,
    pub cover_hash: Option<String>,
    pub start_frame: u64,
    pub end_frame: Option<u64>,
    pub sample_format: Option<SampleFormat>,
}

impl QueueItemView {
    /// Convert into an engine [`TrackRef`] carrying this entry's unique queue `uid`.
    #[must_use]
    pub fn to_track_ref(&self) -> TrackRef {
        let expected_spec = self.sample_format.map(|fmt| {
            let mut spec = StreamSpec::new(self.sample_rate, fmt, self.channels);
            if self.bit_depth > 0 && self.bit_depth <= fmt.container_bits() {
                spec.valid_bits_per_sample = self.bit_depth;
            }
            spec
        });
        TrackRef {
            id: self.uid,
            path: PathBuf::from(&self.file_path),
            start_frame: self.start_frame,
            end_frame: self.end_frame,
            title: Some(self.title.clone()),
            artist: self.artist.clone(),
            album: self.album.clone(),
            expected_spec,
        }
    }

    /// Construct from a persisted library [`TrackRow`].
    #[must_use]
    pub fn from_track_row(uid: u64, row: &TrackRow) -> Self {
        let engine_ref = row.to_track_ref();
        Self {
            uid,
            db_track_id: Some(row.id),
            title: row.title.clone(),
            artist: row.artist_name.clone(),
            album: row.album_title.clone(),
            file_path: row.file_path.clone(),
            duration_ms: row.duration_ms,
            sample_rate: row.sample_rate,
            bit_depth: row.bit_depth,
            channels: row.channels,
            codec: row.codec.clone(),
            cover_hash: row.cover_hash.clone(),
            start_frame: row.start_frame,
            end_frame: row.end_frame,
            sample_format: engine_ref.expected_spec.map(|s| s.sample_format),
        }
    }
}

/// Queue state response sent to the SolidJS UI.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueueSnapshot {
    pub items: Vec<QueueItemView>,
    pub current_index: Option<usize>,
    pub shuffle_enabled: bool,
}

/// Managed Tauri global application state.
pub struct DesktopState {
    pub settings_path: PathBuf,
    pub engine_handle: EngineHandle,
    pub _engine: Mutex<AudioEngine>,
    pub library: LibraryManager,
    pub settings: Mutex<AppSettings>,
    pub queue_items: Mutex<Vec<QueueItemView>>,
    pub original_queue_items: Mutex<Vec<QueueItemView>>,
    pub shuffle_enabled: AtomicBool,
    pub next_queue_uid: AtomicU64,
    pub window_visible: Arc<AtomicBool>,
    pub devices_dirty: Arc<AtomicBool>,
    pub quit_requested: Arc<AtomicBool>,
    pub smtc: Arc<SmtcController>,
    pub power_lock: Arc<PowerLock>,
    pub telemetry_channel: Mutex<Option<tauri::ipc::Channel<bp_engine::PlaybackSnapshot>>>,
}

impl DesktopState {
    /// Allocate a strictly monotonic unique `TrackRef::id` for queue entries.
    #[must_use]
    pub fn alloc_queue_uid(&self) -> u64 {
        self.next_queue_uid.fetch_add(1, Ordering::Relaxed)
    }

    /// Generate a fresh non-zero PRNG seed for queue shuffling.
    #[must_use]
    pub fn next_shuffle_seed(&self) -> u64 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64);
        let salt = self.alloc_queue_uid().wrapping_mul(0xBF58_476D_1CE4_E5B9);
        nanos ^ salt ^ 0x94D0_49BB_1331_11EB
    }

    /// Resolve display metadata for the active queue entry if present.
    #[must_use]
    pub fn find_queue_item_by_uid(&self, uid: u64) -> Option<QueueItemView> {
        self.queue_items
            .lock()
            .ok()
            .and_then(|items| items.iter().find(|it| it.uid == uid).cloned())
    }
}

/// Fisher-Yates shuffle using SplitMix64. If `keep_index` is `Some`, moves that entry
/// to index `0` and shuffles the remaining entries behind it.
pub fn shuffle_items_keeping_first<T>(items: &mut [T], keep_index: Option<usize>, mut seed: u64) {
    if items.len() <= 1 {
        return;
    }
    let start = match keep_index {
        Some(idx) if idx < items.len() => {
            items.swap(0, idx);
            1
        }
        _ => 0,
    };
    let slice = &mut items[start..];
    for i in (1..slice.len()).rev() {
        let r = splitmix64_next(&mut seed);
        let j = (r as usize) % (i + 1);
        slice.swap(i, j);
    }
}

fn splitmix64_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Resolve `%LOCALAPPDATA%\bitperfect` cleanly on Windows without extra dependencies.
#[must_use]
pub fn resolve_app_data_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("bitperfect");
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(home)
            .join("AppData")
            .join("Local")
            .join("bitperfect");
    }
    PathBuf::from(".bitperfect")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_clamp_and_roundtrip_atomically() -> Result<(), String> {
        let mut settings = AppSettings {
            clock_lock_silence_ms: 900,
            ram_preload_cap_bytes: 1024,
            hardware_volume_db: -120.0,
            pure_audio_mode: true,
            ..AppSettings::default()
        };
        let eng = settings.to_engine_config();
        assert_eq!(eng.clock_lock_silence_ms, 500);
        assert_eq!(eng.ram_preload_cap_bytes, 16 * 1024 * 1024);
        assert!((eng.output_policy.hardware_volume_db - (-96.0)).abs() < f32::EPSILON);

        let dir = std::env::temp_dir().join("bp_desktop_settings_test");
        let file = dir.join("settings.json");
        settings.save_atomic(&file)?;
        let reloaded = AppSettings::load_or_default(&file);
        assert_eq!(reloaded.pure_audio_mode, settings.pure_audio_mode);
        let _ = std::fs::remove_dir_all(&dir);
        settings.pure_audio_mode = false;
        Ok(())
    }

    #[test]
    fn queue_item_preserves_dop24_track_ref_spec() {
        let item = QueueItemView {
            uid: 42,
            db_track_id: Some(7),
            title: "DSD Track".to_owned(),
            artist: None,
            album: None,
            file_path: "C:\\Music\\track.dsf".to_owned(),
            duration_ms: 1000,
            sample_rate: 176_400,
            bit_depth: 24,
            channels: 2,
            codec: "DSD64 (DSF)".to_owned(),
            cover_hash: None,
            start_frame: 0,
            end_frame: None,
            sample_format: Some(SampleFormat::DoP24),
        };
        let tr = item.to_track_ref();
        assert_eq!(tr.id, 42);
        assert_eq!(
            tr.expected_spec.map(|s| s.sample_format),
            Some(SampleFormat::DoP24)
        );
    }

    #[test]
    fn settings_migration_upgrades_v0_and_preserves_v1_strict_choice() -> Result<(), String> {
        let dir = std::env::temp_dir().join("bp_desktop_settings_mig_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let file = dir.join("settings.json");

        // Pre-v1 settings JSON without `settings_version` upgrades to Auto Shared Fallback.
        std::fs::write(
            &file,
            r#"{"selected_device_id":null,"output_policy":{"mode":"ExclusiveEvent","allow_shared_fallback":false,"allow_hardware_volume":false,"hardware_volume_db":0.0}}"#,
        )
        .map_err(|e| e.to_string())?;
        let upgraded = AppSettings::load_or_default(&file);
        assert_eq!(upgraded.settings_version, CURRENT_SETTINGS_VERSION);
        assert!(upgraded.output_policy.allow_shared_fallback);

        // Explicit v1 strict Bit-Perfect choice is preserved across restarts.
        let mut strict = AppSettings::default();
        strict.output_policy.allow_shared_fallback = false;
        strict.save_atomic(&file)?;
        let reloaded = AppSettings::load_or_default(&file);
        assert!(!reloaded.output_policy.allow_shared_fallback);

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn shuffle_keeps_active_track_first_and_preserves_all_items() {
        let mut items: Vec<u64> = (1..=12).collect();
        shuffle_items_keeping_first(&mut items, Some(4), 0x1234_5678_9ABC_DEF0);
        assert_eq!(items[0], 5);
        let mut sorted = items.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (1..=12).collect::<Vec<_>>());
        assert_ne!(items[1..], [1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12]);

        let mut full: Vec<u64> = (1..=12).collect();
        shuffle_items_keeping_first(&mut full, None, 0xCAFE_BABE_DEAD_BEEF);
        let mut full_sorted = full.clone();
        full_sorted.sort_unstable();
        assert_eq!(full_sorted, (1..=12).collect::<Vec<_>>());
        assert_ne!(full, (1..=12).collect::<Vec<_>>());
    }

    #[cfg(feature = "custom-protocol")]
    #[test]
    fn custom_protocol_embeds_frontend_assets() {
        const {
            assert!(
                !cfg!(dev),
                "default cargo build/run must embed ui/dist rather than requiring localhost:1420"
            );
        }
    }
}
