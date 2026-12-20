//! Abstract audio output traits separating `bp-engine` pipeline from WASAPI/ASIO/Mock backends.

use std::sync::Arc;

use crossbeam_channel::Sender;

use crate::core::{
    AudioDeviceInfo, EngineError, FormatAdaptation, LatencyTier, OutputBackendInfo, OutputPolicy,
    StreamSpec, VolumeMode,
};
use crate::pipeline::block::RenderChannels;
use crate::pipeline::telemetry::AtomicTelemetry;

/// Hardware format selected after ordered `IsFormatSupported` negotiation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NegotiatedFormat {
    pub requested_spec: StreamSpec,
    pub output_spec: StreamSpec,
    pub backend: OutputBackendInfo,
    pub adaptation: FormatAdaptation,
    pub supports_hardware_volume: bool,
    pub non_bitperfect_reasons: Vec<String>,
}

/// Parameters required to open a hardware or mock render session.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub device_id: String,
    pub device_name: String,
    pub negotiated: NegotiatedFormat,
    pub latency_tier: LatencyTier,
    pub clock_lock_silence_ms: u32,
    pub volume_mode: VolumeMode,
    pub generation: u64,
    pub initial_track_id: u64,
    pub initial_track_start_frame: u64,
    pub initial_total_frames: u64,
}

/// Synchronous control commands dispatched to the Render Thread (which owns all COM objects).
#[derive(Debug)]
pub enum RenderCommand {
    /// Pause stream via `IAudioClient::Stop()` and return exact DAC-audible track frame.
    PauseLocked {
        reply: Sender<Result<(u64, u64), EngineError>>,
    },
    /// Resume previously paused stream via `IAudioClient::Start()`.
    ResumeLocked {
        reply: Sender<Result<(), EngineError>>,
    },
    /// Drain all queued `AudioBlock`s with `generation < min_gen` back into `free_rb` while paused.
    FlushStaleBlocks { min_gen: u64, reply: Sender<()> },
    /// Apply hardware endpoint dB attenuation via `IAudioEndpointVolume` on the COM MTA thread.
    SetHardwareVolumeDb {
        db: f32,
        reply: Sender<Result<(), EngineError>>,
    },
    /// Exit render loop cleanly and release COM objects on the owning thread.
    Shutdown,
}

/// Asynchronous lifecycle notifications emitted from the Render Thread to the Control Thread.
#[derive(Debug)]
pub enum RenderEvent {
    /// All audible frames before a format switch or end-of-queue have drained through the DAC.
    DrainComplete {
        generation: u64,
        ended_track_id: u64,
        format_change_next: bool,
        queue_ended: bool,
    },
    /// Hardware endpoint disconnected or invalidated (`AUDCLNT_E_DEVICE_INVALIDATED`).
    DeviceLost { error: EngineError },
    /// Unrecoverable render-loop failure.
    SessionError { error: EngineError },
}

/// Device hot-plug events forwarded by `IMMNotificationClient` (never blocking RPC threads).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceEvent {
    Added(String),
    Removed(String),
    StateChanged { device_id: String, active: bool },
    DefaultRenderChanged(Option<String>),
}

/// Implemented by WASAPI Exclusive/Shared, MockOutput/CaptureOutput (tests), and Phase 4 ASIO.
pub trait AudioOutput: Send + 'static {
    /// Enumerate available Windows render endpoints and probe Exclusive capabilities.
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError>;

    /// Resolve a specific device ID (or default endpoint when `None`) and probe lossless formats.
    fn resolve_device_id(&self, preferred_id: Option<&str>)
    -> Result<AudioDeviceInfo, EngineError>;

    /// Negotiate native or lossless zero-padded hardware format. Never silently resamples.
    fn negotiate_format(
        &self,
        device_id: &str,
        requested: StreamSpec,
        source_lossless: bool,
        policy: &OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError>;

    /// Open a render session consuming `ready_rx` and recycling spent blocks to `free_tx`.
    /// On failure, returns the original `RenderChannels` so the fixed 16 MiB pool is never lost.
    fn open_session(
        &mut self,
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)>;
}

/// Thread-safe handle to an active render session owned by the Control Thread.
///
/// Implementations MUST NOT touch COM interfaces directly on the caller's thread; all COM
/// operations (`Stop`, `Start`, `IAudioClock`, `IAudioEndpointVolume`) are dispatched to the
/// session's dedicated COM-initialized Render Thread.
pub trait OutputSession: Send {
    /// Hardware buffer frame count reported by `IAudioClient::GetBufferSize()` (or mock sink).
    fn hardware_buffer_frames(&self) -> u32;

    /// Lock-free wake of the Render Thread's stop/command event handle.
    fn signal_stop(&self);

    /// Pause hardware output (`PausedLocked`), returning `(active_track_id, dac_track_frame)`.
    fn pause_locked(&mut self) -> Result<(u64, u64), EngineError>;

    /// Resume hardware output from `PausedLocked`.
    fn resume_locked(&mut self) -> Result<(), EngineError>;

    /// Drain stale blocks (`generation < min_gen`) back into `free_rb` while paused.
    fn flush_stale_blocks(&mut self, min_gen: u64) -> Result<(), EngineError>;

    /// Update hardware endpoint volume (`IAudioEndpointVolume`) on the COM Render Thread.
    fn set_hardware_volume_db(&mut self, db: f32) -> Result<(), EngineError>;

    /// Stop the Render Thread, wait for COM release + `CoUninitialize`, and return `RenderChannels`.
    fn close_and_join(self: Box<Self>) -> Result<RenderChannels, EngineError>;
}
