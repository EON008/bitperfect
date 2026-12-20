//! Headless bit-perfect Windows audio playback engine.

pub mod core;
pub mod decoder;
pub mod output;
pub mod pipeline;
pub mod verify;

pub use core::{
    AudioDeviceInfo, EngineCommand, EngineConfig, EngineError, FormatAdaptation, LatencyTier,
    OutputBackendInfo, OutputModePreference, OutputPolicy, PlaybackSnapshot, PlaybackState,
    SampleFormat, SignalPathReport, SignalVerdict, StreamSpec, TrackRef, TransportMode, UiError,
    VolumeMode, default_channel_mask,
};
pub use output::{
    AudioOutput, CompositeAudioOutput, DeviceEvent, NegotiatedFormat, OutputSession, RenderEvent,
};
pub use pipeline::{AudioEngine, EngineHandle};
