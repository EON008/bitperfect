//! Core domain models, error definitions, and IPC-safe telemetry types.

pub mod error;
pub mod types;

pub use error::EngineError;
pub use types::{
    AudioDeviceInfo, EngineCommand, EngineConfig, FormatAdaptation, LatencyTier, OutputBackendInfo,
    OutputModePreference, OutputPolicy, PlaybackSnapshot, PlaybackState, SampleFormat,
    SignalPathReport, SignalVerdict, StreamSpec, TrackRef, TransportMode, UiError, VolumeMode,
    default_channel_mask,
};
