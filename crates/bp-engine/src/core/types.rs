//! Core audio pipeline data contracts shared across `bp-engine`, `bp-library`, and UI layers.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// Native sample representations flowing through `bp-engine` integer/float lanes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SampleFormat {
    /// 16-bit signed little-endian PCM (2 bytes/sample).
    I16,
    /// 24-bit signed little-endian packed PCM (3 bytes/sample).
    I24P,
    /// 24-bit signed little-endian MSB-aligned in 32-bit container (4 bytes/sample, LSBs = 0x00).
    I24In32,
    /// 32-bit signed little-endian PCM (4 bytes/sample).
    I32,
    /// 32-bit IEEE float little-endian (native float WAV/AIFF or lossy decoders).
    F32,
    /// Phase 4: DSD over PCM v1.1 (0x05/0xFA MSB marker + 16 DSD bits).
    DoP24,
    /// Phase 4: Native 1-bit DSD over ASIO.
    DsdRaw,
}

impl SampleFormat {
    /// Bytes occupied by a single sample of one channel in interleaved `AudioBlock` buffers.
    #[must_use]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::I24P => 3,
            Self::I24In32 | Self::I32 | Self::F32 | Self::DoP24 => 4,
            // 16 consecutive 1-bit DSD samples per frame/channel (`dsd.rs` / ASIO `DsdRaw`).
            Self::DsdRaw => 2,
        }
    }

    /// Container bit width (`wBitsPerSample` in `WAVEFORMATEX`).
    #[must_use]
    pub const fn container_bits(self) -> u16 {
        match self {
            Self::I16 => 16,
            Self::I24P => 24,
            Self::I24In32 | Self::I32 | Self::F32 | Self::DoP24 => 32,
            Self::DsdRaw => 1,
        }
    }

    /// Default significant bit width (`wValidBitsPerSample` in `WAVEFORMATEXTENSIBLE`).
    #[must_use]
    pub const fn default_valid_bits(self) -> u16 {
        match self {
            Self::I16 => 16,
            Self::I24P | Self::I24In32 | Self::DoP24 => 24,
            Self::I32 | Self::F32 => 32,
            Self::DsdRaw => 1,
        }
    }

    /// Returns `true` if this lane carries DSD audio (`DoP24` or `DsdRaw`).
    #[must_use]
    pub const fn is_dsd(self) -> bool {
        matches!(self, Self::DoP24 | Self::DsdRaw)
    }

    /// Returns `true` for IEEE float format.
    #[must_use]
    pub const fn is_float(self) -> bool {
        matches!(self, Self::F32)
    }
}

/// Exact hardware/stream audio format parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StreamSpec {
    pub sample_rate: u32,
    pub sample_format: SampleFormat,
    pub valid_bits_per_sample: u16,
    pub channels: u16,
    /// Windows `WAVEFORMATEXTENSIBLE::dwChannelMask` (SMPTE channel order).
    pub channel_mask: u32,
}

impl StreamSpec {
    /// Construct a `StreamSpec` with default valid bits and default Windows SMPTE channel mask.
    #[must_use]
    pub const fn new(sample_rate: u32, sample_format: SampleFormat, channels: u16) -> Self {
        Self {
            sample_rate,
            sample_format,
            valid_bits_per_sample: sample_format.default_valid_bits(),
            channels,
            channel_mask: default_channel_mask(channels),
        }
    }

    /// Construct a `StreamSpec` with explicit valid bits (e.g., 20-bit master inside `I24In32`).
    #[must_use]
    pub const fn with_valid_bits(
        sample_rate: u32,
        sample_format: SampleFormat,
        valid_bits_per_sample: u16,
        channels: u16,
        channel_mask: u32,
    ) -> Self {
        Self {
            sample_rate,
            sample_format,
            valid_bits_per_sample,
            channels,
            channel_mask,
        }
    }

    /// Bytes per complete multi-channel frame (`nBlockAlign`).
    #[must_use]
    pub const fn block_align(&self) -> usize {
        self.channels as usize * self.sample_format.bytes_per_sample()
    }

    /// Average bytes per second (`nAvgBytesPerSec`).
    #[must_use]
    pub const fn bytes_per_second(&self) -> u64 {
        self.sample_rate as u64 * self.block_align() as u64
    }
}

impl fmt::Display for StreamSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} Hz / {:?} ({}-in-{}) / {} ch (mask 0x{:08X})",
            self.sample_rate,
            self.sample_format,
            self.valid_bits_per_sample,
            self.sample_format.container_bits(),
            self.channels,
            self.channel_mask
        )
    }
}

/// Default Windows SMPTE `dwChannelMask` for standard channel counts.
#[must_use]
pub const fn default_channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x0000_0004, // SPEAKER_FRONT_CENTER
        2 => 0x0000_0003, // KSAUDIO_SPEAKER_STEREO (FL, FR)
        4 => 0x0000_0033, // KSAUDIO_SPEAKER_QUAD (FL, FR, BL, BR)
        6 => 0x0000_003F, // KSAUDIO_SPEAKER_5POINT1 (FL, FR, FC, LFE, BL, BR)
        8 => 0x0000_063F, // KSAUDIO_SPEAKER_7POINT1_SURROUND (FL, FR, FC, LFE, BL, BR, SL, SR)
        _ => {
            if channels >= 32 {
                u32::MAX
            } else {
                (1u32 << channels) - 1
            }
        }
    }
}

/// Queue entry identifying an audio file or virtual CUE track slice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackRef {
    pub id: u64,
    pub path: PathBuf,
    /// First PCM frame of this track (0 for regular files, >0 for CUE virtual tracks).
    pub start_frame: u64,
    /// Exclusive end PCM frame (`None` = decode until EOF).
    pub end_frame: Option<u64>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub expected_spec: Option<StreamSpec>,
}

impl TrackRef {
    /// Convenience constructor for a full audio file track.
    #[must_use]
    pub fn from_path(id: u64, path: impl Into<PathBuf>) -> Self {
        Self {
            id,
            path: path.into(),
            start_frame: 0,
            end_frame: None,
            title: None,
            artist: None,
            album: None,
            expected_spec: None,
        }
    }
}

/// How the source bytes were fed into the decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransportMode {
    DiskStreaming,
    CompressedRamPreload,
}

/// How source samples map onto the negotiated hardware format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FormatAdaptation {
    Direct,
    ZeroPadded {
        from_bits: u16,
        to_container_bits: u16,
    },
    DoP24,
    LossyToPcm,
}

/// Active output transport driver path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputBackendInfo {
    WasapiExclusiveEvent,
    WasapiExclusivePoll,
    WasapiShared,
    AsioNative,
    MockCapture,
}

/// Volume control state enforced on the signal path.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum VolumeMode {
    /// Software volume bypassed and locked at 100% (0.0 dB).
    LockedUnity,
    /// DAC/driver reports hardware endpoint volume attenuation (`ENDPOINT_HARDWARE_SUPPORT_VOLUME`).
    HardwareEndpointDb(f32),
}

/// Honest classification of the active signal path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignalVerdict {
    /// Lossless source, exact native format & rate match, zero DSP/volume scaling.
    BitPerfect,
    /// Lossless source, LSB zero-padded to wider integer container (mathematically bit-identical).
    LosslessZeroPadded,
    /// Lossy source, WASAPI Shared mixer active, or non-unity software/float conversion active.
    NonBitPerfect { reasons: Vec<String> },
}

/// Immutable per-stream signal path report computed from actual negotiated hardware state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalPathReport {
    pub verdict: SignalVerdict,
    pub source_codec: String,
    pub source_lossless: bool,
    pub source_spec: StreamSpec,
    pub output_spec: StreamSpec,
    pub transport_mode: TransportMode,
    pub format_adaptation: FormatAdaptation,
    pub output_backend: OutputBackendInfo,
    pub volume_mode: VolumeMode,
    pub device_name: String,
    pub hardware_buffer_frames: u32,
}

/// Playback lifecycle states owned by the Control Thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackState {
    Stopped,
    Loading,
    Playing,
    /// Stream paused with exclusive device handle retained for instant (<20 ms) resume.
    PausedLocked,
    /// Stream paused and exclusive device released so other Windows apps regain audio access.
    PausedReleased,
    Reconfiguring,
    DeviceLost,
    Error,
}

/// Hardware period buffer tier in WASAPI Exclusive mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LatencyTier {
    /// Minimum device period (`hnsMinPeriod`).
    Low,
    /// Default device period (`hnsDefaultPeriod`).
    #[default]
    Balanced,
    /// 2x default device period (higher resilience for heavy loads / high sample rates).
    Safe,
}

/// User output driver mode preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OutputModePreference {
    #[default]
    ExclusiveEvent,
    ExclusivePoll,
    SharedFallback,
}

/// Policy governing format negotiation and output mode selection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputPolicy {
    pub mode: OutputModePreference,
    /// Must be explicitly `true` before `WasapiShared` is ever permitted (never silent).
    pub allow_shared_fallback: bool,
    /// Enables `IAudioEndpointVolume` only when DAC supports hardware volume and DoP is inactive.
    pub allow_hardware_volume: bool,
    pub hardware_volume_db: f32,
}

impl Default for OutputPolicy {
    fn default() -> Self {
        Self {
            mode: OutputModePreference::ExclusiveEvent,
            allow_shared_fallback: false,
            allow_hardware_volume: false,
            hardware_volume_db: 0.0,
        }
    }
}

/// User-configurable engine parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EngineConfig {
    /// Digital silence inserted after DAC reopen/sample-rate switch (`0..=300 ms`).
    pub clock_lock_silence_ms: u32,
    /// Maximum compressed source bytes preloaded into RAM (`<= 512 MiB` default).
    pub ram_preload_cap_bytes: u64,
    /// Idle delay before transitioning `PausedLocked` -> `PausedReleased` (`None` = Never).
    pub pause_release_delay_ms: Option<u64>,
    pub latency_tier: LatencyTier,
    pub output_policy: OutputPolicy,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            clock_lock_silence_ms: 100,
            ram_preload_cap_bytes: 512 * 1024 * 1024,
            pause_release_delay_ms: Some(10_000),
            latency_tier: LatencyTier::Balanced,
            output_policy: OutputPolicy::default(),
        }
    }
}

/// Metadata describing an audio output endpoint discovered by the active backend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub supports_exclusive: bool,
    pub supports_hardware_volume: bool,
    pub max_channels: u16,
    pub supported_sample_rates: Vec<u32>,
    pub supported_formats: Vec<SampleFormat>,
}

/// Structured error payload serialized to CLI/UI consumers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiError {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

/// Commands accepted by the engine's Control Thread.
#[derive(Clone, Debug)]
pub enum EngineCommand {
    SetQueue {
        tracks: Vec<TrackRef>,
        start_index: usize,
    },
    /// Replace the queue order around the currently active track without interrupting playback.
    UpdateQueueOrder {
        tracks: Vec<TrackRef>,
        current_index: usize,
    },
    Play,
    Pause {
        release_immediately: bool,
    },
    Resume,
    Stop,
    Next,
    Previous,
    Seek {
        target_frame: u64,
    },
    SelectDevice {
        device_id: Option<String>,
        policy: OutputPolicy,
    },
    SetConfig(EngineConfig),
    SetHardwareVolumeDb(f32),
    Shutdown,
}

/// Lightweight playback telemetry snapshot pushed over IPC or read by CLI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaybackSnapshot {
    pub state: PlaybackState,
    pub active_track_id: Option<u64>,
    pub queue_index: Option<usize>,
    pub queue_len: usize,
    pub position_frames: u64,
    pub total_frames: u64,
    pub xrun_count: u64,
    pub peak_l: f32,
    pub peak_r: f32,
    pub signal_path: Option<SignalPathReport>,
    pub last_error: Option<UiError>,
}

impl Default for PlaybackSnapshot {
    fn default() -> Self {
        Self {
            state: PlaybackState::Stopped,
            active_track_id: None,
            queue_index: None,
            queue_len: 0,
            position_frames: 0,
            total_frames: 0,
            xrun_count: 0,
            peak_l: 0.0,
            peak_r: 0.0,
            signal_path: None,
            last_error: None,
        }
    }
}
