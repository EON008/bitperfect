//! Testable WASAPI client backend trait isolating alignment-retry & error recovery logic
//! so Level 3 fault-injection tests run deterministically on CI without physical DAC hardware.

use crate::core::{EngineError, LatencyTier, OutputBackendInfo, StreamSpec};

/// Hardware period parameters queried from `IAudioClient::GetDevicePeriod`.
#[derive(Clone, Copy, Debug)]
pub struct DevicePeriods {
    pub default_period_hns: i64,
    pub min_period_hns: i64,
}

/// Abstracted single-session WASAPI endpoint lifecycle executed inside the Render Thread (`COM MTA`).
pub trait WasapiClientOps {
    fn get_device_period(&self) -> Result<DevicePeriods, EngineError>;
    fn initialize_stream(
        &mut self,
        backend: OutputBackendInfo,
        spec: StreamSpec,
        buffer_duration_hns: i64,
        periodicity_hns: i64,
    ) -> Result<(), EngineError>;
    fn recreate_client(&mut self) -> Result<(), EngineError>;
    fn get_buffer_size(&self) -> Result<u32, EngineError>;
    fn get_current_padding(&self) -> Result<u32, EngineError>;
    fn set_event_handle(&self, event_handle_raw: isize) -> Result<(), EngineError>;
    fn start(&self) -> Result<(), EngineError>;
    fn stop(&self) -> Result<(), EngineError>;
    /// Acquire a render buffer slice (`GetBuffer`) of `frames` audio frames, invoke `fill`, and
    /// release (`ReleaseBuffer`). Keeping slice access scoped prevents holding raw COM pointers.
    fn write_buffer<F>(&self, frames: u32, block_align: usize, fill: F) -> Result<(), EngineError>
    where
        F: FnOnce(&mut [u8]);
    fn get_clock_frequency(&self) -> Result<u64, EngineError>;
    fn get_clock_position(&self) -> Result<u64, EngineError>;
    fn set_hardware_volume_db(&self, db: f32) -> Result<(), EngineError>;
}

/// Compute initial `hns` period duration for the selected `LatencyTier`.
#[must_use]
pub fn select_period_hns(
    periods: DevicePeriods,
    tier: LatencyTier,
    backend: OutputBackendInfo,
) -> (i64, i64) {
    let safe_min = if periods.min_period_hns > 0 {
        periods.min_period_hns
    } else {
        periods.default_period_hns
    };
    let safe_default = periods.default_period_hns.max(safe_min).max(10_000);
    let base = match tier {
        LatencyTier::Low => safe_min.max(10_000),
        LatencyTier::Balanced => safe_default,
        LatencyTier::Safe => safe_default.saturating_mul(2),
    };
    match backend {
        OutputBackendInfo::WasapiExclusiveEvent => {
            // Microsoft contract: in Event-Driven Exclusive mode, hnsBufferDuration == hnsPeriodicity.
            (base, base)
        }
        OutputBackendInfo::WasapiExclusivePoll => (base.saturating_mul(3), 0),
        OutputBackendInfo::WasapiShared => (base.saturating_mul(2), 0),
        _ => (base, base),
    }
}

/// Execute Microsoft's mandated WASAPI Exclusive initialization sequence including:
/// 1. `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED` -> `GetBufferSize()` -> recompute aligned `hns` ->
///    drop & recreate `IAudioClient` -> retry `Initialize`.
/// 2. `AUDCLNT_E_INVALID_DEVICE_PERIOD` -> clamp to `default_period_hns` and retry once.
pub fn initialize_with_alignment_recovery<B: WasapiClientOps>(
    client: &mut B,
    backend: OutputBackendInfo,
    spec: StreamSpec,
    tier: LatencyTier,
) -> Result<(u32, i64), EngineError> {
    let periods = client.get_device_period()?;
    let (mut hns_buf, mut hns_per) = select_period_hns(periods, tier, backend);

    match client.initialize_stream(backend, spec, hns_buf, hns_per) {
        Ok(()) => {}
        Err(EngineError::BufferSizeNotAligned) => {
            let aligned_frames = client.get_buffer_size()?;
            hns_buf = ((10_000_000.0 / f64::from(spec.sample_rate.max(1)))
                * f64::from(aligned_frames)
                + 0.5) as i64;
            if backend == OutputBackendInfo::WasapiExclusiveEvent {
                hns_per = hns_buf;
            }
            client.recreate_client()?;
            client.initialize_stream(backend, spec, hns_buf, hns_per)?;
        }
        Err(EngineError::InvalidDevicePeriod) => {
            let fallback_buf = match backend {
                OutputBackendInfo::WasapiExclusiveEvent => periods.default_period_hns,
                _ => periods.default_period_hns.saturating_mul(2),
            };
            let fallback_per = if backend == OutputBackendInfo::WasapiExclusiveEvent {
                fallback_buf
            } else {
                0
            };
            client.recreate_client()?;
            client.initialize_stream(backend, spec, fallback_buf, fallback_per)?;
            hns_buf = fallback_buf;
        }
        Err(err) => return Err(err),
    }

    let buffer_frames = client.get_buffer_size()?;
    Ok((buffer_frames, hns_buf))
}
