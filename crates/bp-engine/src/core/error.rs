//! Structured error types and Windows WASAPI diagnostics for `bp-engine`.

use std::path::PathBuf;
use thiserror::Error;

use crate::core::types::{StreamSpec, UiError};

/// All structured errors surfaced by the audio engine.
#[derive(Debug, Error)]
pub enum EngineError {
    /// WASAPI rejected the requested period alignment (recovered internally when possible).
    #[error("WASAPI exclusive buffer size is not aligned (AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED)")]
    BufferSizeNotAligned,

    /// Audio endpoint was unplugged, reset, or invalidated by Windows.
    #[error("Audio device was disconnected or invalidated (AUDCLNT_E_DEVICE_INVALIDATED)")]
    DeviceInvalidated,

    /// Another process holds an Exclusive Mode handle on the target device.
    #[error("Device is currently locked in Exclusive Mode by another application")]
    DeviceInUse,

    /// Exclusive control is disabled in Windows Sound Settings for this endpoint.
    #[error(
        "Exclusive mode is disabled for this device. Enable 'Allow applications to take exclusive control of this device' in Windows Sound Settings."
    )]
    ExclusiveModeNotAllowed,

    /// Hardware rejected native format and all lossless zero-padded variants.
    #[error("Device '{device}' rejected native format ({requested}) with no lossless fallback")]
    UnsupportedHardwareFormat {
        device: String,
        requested: StreamSpec,
    },

    /// Requested device period was rejected by the endpoint driver.
    #[error("Audio driver rejected requested buffer period (AUDCLNT_E_INVALID_DEVICE_PERIOD)")]
    InvalidDevicePeriod,

    /// Requested audio endpoint ID was not found or is inactive.
    #[error("Audio device '{device_id}' was not found or is not active")]
    DeviceNotFound { device_id: String },

    /// Windows COM call failed.
    #[error("Windows COM error in {context}: HRESULT 0x{hresult:08X}")]
    ComError { context: String, hresult: i32 },

    /// Windows Win32 API failure.
    #[error("Windows API error in {context}: code {code}")]
    WindowsError { context: String, code: i32 },

    /// File or media source I/O failure.
    #[error("I/O failure{}: {source}", format_opt_path(.path))]
    Io {
        path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },

    /// Demuxer or decoder failure.
    #[error("Decode failure{}: {message}", format_opt_path(.path))]
    Decode {
        path: Option<PathBuf>,
        message: String,
    },

    /// Unsupported or unprobed audio codec.
    #[error("Unsupported audio codec: {codec}")]
    UnsupportedCodec { codec: String },

    /// Media container contains no playable audio track.
    #[error("No playable audio track found{}", format_opt_path(.path))]
    NoAudioTrack { path: Option<PathBuf> },

    /// Too many consecutive corrupt frames were encountered in a track.
    #[error("Track failed after skipping {skipped_packets} consecutive corrupt packets{}", format_opt_path(.path))]
    CorruptStreamExceeded {
        path: Option<PathBuf>,
        skipped_packets: u32,
    },

    /// INV-6: Volume adjustment attempted while DoP24 output is active.
    #[error("Volume controls are hard-locked to unity (0.0 dB) while DoP24 DSD output is active")]
    DoPVolumeLocked,

    /// Internal engine command or event channel disconnected.
    #[error("Engine control channel closed")]
    ChannelClosed,

    /// Invalid state machine transition or configuration parameter.
    #[error("Invalid engine state: {message}")]
    InvalidState { message: String },
}

fn format_opt_path(path: &Option<PathBuf>) -> String {
    match path {
        Some(p) => format!(" ({})", p.display()),
        None => String::new(),
    }
}

impl EngineError {
    /// Convert any `EngineError` into a structured UI diagnostic payload.
    #[must_use]
    pub fn to_ui_error(&self) -> UiError {
        let (code, hint) = match self {
            Self::BufferSizeNotAligned => (
                "BUFFER_NOT_ALIGNED",
                Some("Try switching Latency Tier to Balanced or Safe.".to_owned()),
            ),
            Self::DeviceInvalidated => (
                "DEVICE_INVALIDATED",
                Some("Reconnect the DAC; playback will auto-recover when available.".to_owned()),
            ),
            Self::DeviceInUse => (
                "DEVICE_IN_USE",
                Some("Close other exclusive audio apps (DAWs, media players) using this DAC.".to_owned()),
            ),
            Self::ExclusiveModeNotAllowed => (
                "EXCLUSIVE_NOT_ALLOWED",
                Some(
                    "Open Sound Settings -> More sound settings -> Properties -> Advanced and enable 'Allow applications to take exclusive control of this device'."
                        .to_owned(),
                ),
            ),
            Self::UnsupportedHardwareFormat { .. } => (
                "UNSUPPORTED_FORMAT",
                Some(
                    "This device rejected native WASAPI Exclusive playback (common for Bluetooth speakers/headsets or rate-locked drivers). Enable Auto Shared Fallback or switch to an Exclusive DAC."
                        .to_owned(),
                ),
            ),
            Self::InvalidDevicePeriod => (
                "INVALID_PERIOD",
                Some("Switch Latency Tier from Low to Balanced or Safe, or enable Polling fallback.".to_owned()),
            ),
            Self::DeviceNotFound { .. } => (
                "DEVICE_NOT_FOUND",
                Some("Select an active audio output device.".to_owned()),
            ),
            Self::DoPVolumeLocked => (
                "DOP_VOLUME_LOCKED",
                Some("Use your external DAC or amplifier hardware knob to adjust DSD volume.".to_owned()),
            ),
            Self::ComError { .. } | Self::WindowsError { .. } => ("WINDOWS_AUDIO_ERROR", None),
            Self::Io { .. } => ("IO_ERROR", None),
            Self::Decode { .. }
            | Self::UnsupportedCodec { .. }
            | Self::NoAudioTrack { .. }
            | Self::CorruptStreamExceeded { .. } => ("DECODE_ERROR", None),
            Self::ChannelClosed | Self::InvalidState { .. } => ("ENGINE_ERROR", None),
        };

        UiError {
            code: code.to_owned(),
            message: self.to_string(),
            hint,
        }
    }
}
