//! Audio output backend abstractions, multi-backend router, and Windows WASAPI driver.

pub mod traits;
#[cfg(windows)]
pub mod wasapi;

use std::sync::Arc;

use crossbeam_channel::Sender;

use crate::core::{AudioDeviceInfo, EngineError, OutputPolicy, StreamSpec};
use crate::pipeline::block::RenderChannels;
use crate::pipeline::telemetry::AtomicTelemetry;
pub use traits::{
    AudioOutput, DeviceEvent, NegotiatedFormat, OutputSession, RenderCommand, RenderEvent,
    SessionConfig,
};

/// Composite `AudioOutput` unifying multiple hardware/driver backends (e.g. WASAPI + ASIO)
/// behind a single engine instance and unified device picker.
pub struct CompositeAudioOutput {
    backends: Vec<Box<dyn AudioOutput>>,
}

impl CompositeAudioOutput {
    /// Construct a composite router; index 0 MUST be the primary default backend (WASAPI).
    #[must_use]
    pub fn new(backends: Vec<Box<dyn AudioOutput>>) -> Self {
        Self { backends }
    }
}

impl AudioOutput for CompositeAudioOutput {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError> {
        let mut combined = Vec::new();
        let mut first_err: Option<EngineError> = None;

        for (idx, backend) in self.backends.iter().enumerate() {
            match backend.enumerate_devices() {
                Ok(mut list) => combined.append(&mut list),
                Err(err) => {
                    if idx == 0 && first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }

        if combined.is_empty()
            && let Some(err) = first_err
        {
            return Err(err);
        }
        Ok(combined)
    }

    fn resolve_device_id(
        &self,
        preferred_id: Option<&str>,
    ) -> Result<AudioDeviceInfo, EngineError> {
        let Some(pref) = preferred_id else {
            let primary = self
                .backends
                .first()
                .ok_or_else(|| EngineError::DeviceNotFound {
                    device_id: "<default>".to_owned(),
                })?;
            return primary.resolve_device_id(None);
        };

        for backend in &self.backends {
            match backend.resolve_device_id(Some(pref)) {
                Ok(dev) => return Ok(dev),
                Err(EngineError::DeviceNotFound { .. }) => continue,
                Err(err) => return Err(err),
            }
        }
        Err(EngineError::DeviceNotFound {
            device_id: pref.to_owned(),
        })
    }

    fn negotiate_format(
        &self,
        device_id: &str,
        requested: StreamSpec,
        source_lossless: bool,
        policy: &OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError> {
        for backend in &self.backends {
            match backend.negotiate_format(device_id, requested, source_lossless, policy) {
                Ok(neg) => return Ok(neg),
                Err(EngineError::DeviceNotFound { .. }) => continue,
                Err(err) => return Err(err),
            }
        }
        Err(EngineError::DeviceNotFound {
            device_id: device_id.to_owned(),
        })
    }

    fn open_session(
        &mut self,
        config: SessionConfig,
        mut channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        let target_id = config.device_id.clone();
        for backend in &mut self.backends {
            match backend.open_session(
                config.clone(),
                channels,
                Arc::clone(&telemetry),
                events_tx.clone(),
            ) {
                Ok(sess) => return Ok(sess),
                Err((EngineError::DeviceNotFound { .. }, recovered)) => {
                    channels = recovered;
                    continue;
                }
                Err((err, recovered)) => return Err((err, recovered)),
            }
        }
        Err((
            EngineError::DeviceNotFound {
                device_id: target_id,
            },
            channels,
        ))
    }
}
