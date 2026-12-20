//! Pure-Rust deterministic `CaptureOutput` sink implementing `AudioOutput` + `OutputSession`
//! using the exact production `RenderLoopState::fill_period_zero_alloc` path.

use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TryRecvError};

use crate::core::{
    AudioDeviceInfo, EngineError, FormatAdaptation, OutputBackendInfo, OutputPolicy, SampleFormat,
    StreamSpec,
};
use crate::output::traits::{
    AudioOutput, NegotiatedFormat, OutputSession, RenderCommand, RenderEvent, SessionConfig,
};
use crate::output::wasapi::format::ordered_exclusive_probe_candidates;
use crate::output::wasapi::session::RenderLoopState;
use crate::pipeline::block::RenderChannels;
use crate::pipeline::telemetry::AtomicTelemetry;

/// Hardware capabilities simulated by `CaptureOutput`.
#[derive(Clone, Debug)]
pub struct CaptureDeviceProfile {
    pub id: String,
    pub name: String,
    pub supported_formats: Vec<SampleFormat>,
    pub supported_rates: Vec<u32>,
    pub hardware_buffer_frames: u32,
}

impl CaptureDeviceProfile {
    /// Ideal DAC accepting every PCM & float lane at all standard audiophile rates.
    #[must_use]
    pub fn ideal() -> Self {
        Self {
            id: "mock-dac-ideal".to_owned(),
            name: "Mock Reference DAC (Native)".to_owned(),
            supported_formats: vec![
                SampleFormat::I16,
                SampleFormat::I24P,
                SampleFormat::I24In32,
                SampleFormat::I32,
                SampleFormat::F32,
            ],
            supported_rates: vec![
                44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000, 705_600,
            ],
            hardware_buffer_frames: 480,
        }
    }

    /// Simulates an XMOS/Amanero USB DAC that rejects packed 24-bit (`I24P`) and expects `I24In32`.
    #[must_use]
    pub fn xmos_24in32_only() -> Self {
        Self {
            id: "mock-dac-xmos".to_owned(),
            name: "Mock XMOS USB DAC (I24In32)".to_owned(),
            supported_formats: vec![SampleFormat::I16, SampleFormat::I24In32, SampleFormat::I32],
            supported_rates: vec![44_100, 48_000, 88_200, 96_000, 176_400, 192_000],
            hardware_buffer_frames: 480,
        }
    }

    /// Simulates a 32-bit-container-only driver rejecting 16-bit and packed 24-bit (`I24In32` / `I32`).
    #[must_use]
    pub fn container_32bit_only() -> Self {
        Self {
            id: "mock-dac-32bit".to_owned(),
            name: "Mock 32-Bit Container DAC".to_owned(),
            supported_formats: vec![SampleFormat::I24In32, SampleFormat::I32],
            supported_rates: vec![44_100, 48_000, 88_200, 96_000, 176_400, 192_000],
            hardware_buffer_frames: 480,
        }
    }
}

/// Captured PCM bytes and metadata for one opened hardware session.
#[derive(Clone, Debug)]
pub struct CapturedSession {
    pub spec: StreamSpec,
    pub adaptation: FormatAdaptation,
    pub hardware_buffer_frames: u32,
    pub prefill_zero_bytes: usize,
    pub captured_bytes: Vec<u8>,
}

/// Pure-Rust sink driving `AudioEngine` deterministically for SHA-256 & pipeline tests.
pub struct CaptureOutput {
    profile: CaptureDeviceProfile,
    sessions: Arc<Mutex<Vec<CapturedSession>>>,
}

impl CaptureOutput {
    #[must_use]
    pub fn new(profile: CaptureDeviceProfile) -> Self {
        Self {
            profile,
            sessions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    #[must_use]
    pub fn captured_sessions(&self) -> Arc<Mutex<Vec<CapturedSession>>> {
        Arc::clone(&self.sessions)
    }
}

impl AudioOutput for CaptureOutput {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError> {
        Ok(vec![AudioDeviceInfo {
            id: self.profile.id.clone(),
            name: self.profile.name.clone(),
            is_default: true,
            supports_exclusive: true,
            supports_hardware_volume: false,
            max_channels: 8,
            supported_sample_rates: self.profile.supported_rates.clone(),
            supported_formats: self.profile.supported_formats.clone(),
        }])
    }

    fn resolve_device_id(
        &self,
        preferred_id: Option<&str>,
    ) -> Result<AudioDeviceInfo, EngineError> {
        if let Some(id) = preferred_id {
            if id != self.profile.id {
                return Err(EngineError::DeviceNotFound {
                    device_id: id.to_owned(),
                });
            }
        }
        Ok(AudioDeviceInfo {
            id: self.profile.id.clone(),
            name: self.profile.name.clone(),
            is_default: true,
            supports_exclusive: true,
            supports_hardware_volume: false,
            max_channels: 8,
            supported_sample_rates: self.profile.supported_rates.clone(),
            supported_formats: self.profile.supported_formats.clone(),
        })
    }

    fn negotiate_format(
        &self,
        _device_id: &str,
        requested: StreamSpec,
        source_lossless: bool,
        _policy: &OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError> {
        if !self
            .profile
            .supported_rates
            .contains(&requested.sample_rate)
        {
            return Err(EngineError::UnsupportedHardwareFormat {
                device: self.profile.name.clone(),
                requested,
            });
        }
        for (cand_spec, adaptation, reasons) in
            ordered_exclusive_probe_candidates(requested, source_lossless)
        {
            if self
                .profile
                .supported_formats
                .contains(&cand_spec.sample_format)
            {
                return Ok(NegotiatedFormat {
                    requested_spec: requested,
                    output_spec: cand_spec,
                    backend: OutputBackendInfo::MockCapture,
                    adaptation,
                    supports_hardware_volume: false,
                    non_bitperfect_reasons: reasons,
                });
            }
        }
        Err(EngineError::UnsupportedHardwareFormat {
            device: self.profile.name.clone(),
            requested,
        })
    }

    fn open_session(
        &mut self,
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        let hw_frames = self.profile.hardware_buffer_frames.max(64);
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let sessions_arc = Arc::clone(&self.sessions);
        let channels_slot = Arc::new(Mutex::new(Some(channels)));
        let channels_worker = Arc::clone(&channels_slot);

        let join_handle = match thread::Builder::new()
            .name("bp-mock-capture".to_owned())
            .spawn(move || {
                let channels = channels_worker
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .unwrap_or_else(|| {
                        let (free_tx, _) = rtrb::RingBuffer::new(0);
                        let (_, ready_rx) = rtrb::RingBuffer::new(0);
                        RenderChannels { ready_rx, free_tx }
                    });
                run_capture_loop(
                    config,
                    hw_frames,
                    channels,
                    telemetry,
                    events_tx,
                    cmd_rx,
                    sessions_arc,
                )
            }) {
            Ok(h) => h,
            Err(io_err) => {
                let recovered = channels_slot
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .unwrap_or_else(|| {
                        let (free_tx, _) = rtrb::RingBuffer::new(0);
                        let (_, ready_rx) = rtrb::RingBuffer::new(0);
                        RenderChannels { ready_rx, free_tx }
                    });
                return Err((
                    EngineError::Io {
                        path: None,
                        source: io_err,
                    },
                    recovered,
                ));
            }
        };

        Ok(Box::new(CaptureSession {
            cmd_tx,
            hardware_frames: hw_frames,
            join_handle: Some(join_handle),
        }))
    }
}

struct CaptureSession {
    cmd_tx: Sender<RenderCommand>,
    hardware_frames: u32,
    join_handle: Option<JoinHandle<RenderChannels>>,
}

impl OutputSession for CaptureSession {
    fn hardware_buffer_frames(&self) -> u32 {
        self.hardware_frames
    }

    fn signal_stop(&self) {}

    fn pause_locked(&mut self) -> Result<(u64, u64), EngineError> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.cmd_tx
            .send(RenderCommand::PauseLocked { reply: tx })
            .map_err(|_| EngineError::ChannelClosed)?;
        rx.recv().map_err(|_| EngineError::ChannelClosed)?
    }

    fn resume_locked(&mut self) -> Result<(), EngineError> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.cmd_tx
            .send(RenderCommand::ResumeLocked { reply: tx })
            .map_err(|_| EngineError::ChannelClosed)?;
        rx.recv().map_err(|_| EngineError::ChannelClosed)?
    }

    fn flush_stale_blocks(&mut self, min_gen: u64) -> Result<(), EngineError> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.cmd_tx
            .send(RenderCommand::FlushStaleBlocks { min_gen, reply: tx })
            .map_err(|_| EngineError::ChannelClosed)?;
        rx.recv().map_err(|_| EngineError::ChannelClosed)
    }

    fn set_hardware_volume_db(&mut self, _db: f32) -> Result<(), EngineError> {
        Ok(())
    }

    fn close_and_join(mut self: Box<Self>) -> Result<RenderChannels, EngineError> {
        let _ = self.cmd_tx.send(RenderCommand::Shutdown);
        if let Some(h) = self.join_handle.take() {
            h.join().map_err(|_| EngineError::ChannelClosed)
        } else {
            Err(EngineError::ChannelClosed)
        }
    }
}

fn run_capture_loop(
    config: SessionConfig,
    hw_frames: u32,
    mut channels: RenderChannels,
    telemetry: Arc<AtomicTelemetry>,
    events_tx: Sender<RenderEvent>,
    cmd_rx: Receiver<RenderCommand>,
    sessions_arc: Arc<Mutex<Vec<CapturedSession>>>,
) -> RenderChannels {
    let spec = config.negotiated.output_spec;
    let block_align = spec.block_align().max(1);
    let mut state = RenderLoopState::new(
        spec,
        OutputBackendInfo::MockCapture,
        hw_frames,
        u64::from(spec.sample_rate.max(1)),
        config.clock_lock_silence_ms,
        config.generation,
        config.initial_track_id,
        config.initial_track_start_frame,
    );

    let prefill_bytes = hw_frames as usize * block_align;
    let mut captured = Vec::<u8>::new();
    captured.extend(std::iter::repeat_n(0u8, prefill_bytes));
    state.account_prefill_zeros(hw_frames);

    let mut period_buf = vec![0u8; hw_frames as usize * block_align];
    let mut simulated_clock_frames: u64 = 0;

    loop {
        let mut exit = false;
        loop {
            match cmd_rx.try_recv() {
                Ok(RenderCommand::PauseLocked { reply }) => {
                    state.paused_locked = true;
                    let res = state.pos_map.resolve(simulated_clock_frames).map_or(
                        (state.last_track_id, state.last_track_frame),
                        |(t, f, _, _)| (t, f),
                    );
                    let _ = reply.send(Ok(res));
                }
                Ok(RenderCommand::ResumeLocked { reply }) => {
                    state.paused_locked = false;
                    let _ = reply.send(Ok(()));
                }
                Ok(RenderCommand::FlushStaleBlocks { min_gen, reply }) => {
                    state.flush_stale_to_free(min_gen, &mut channels);
                    let _ = reply.send(());
                }
                Ok(RenderCommand::SetHardwareVolumeDb { reply, .. }) => {
                    let _ = reply.send(Ok(()));
                }
                Ok(RenderCommand::Shutdown) => {
                    exit = true;
                    break;
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        if exit {
            break;
        }

        if state.paused_locked {
            thread::sleep(Duration::from_millis(2));
            continue;
        }

        // Wait briefly when `ready_rx` is empty or holds only a single partial/seek-remainder
        // block during active decode (real hardware paces ~10 ms per period, whereas an unpaced
        // test sink must not outrun `DecodeThread` under parallel test CPU contention).
        if !state.is_draining_or_idle() {
            if channels.ready_rx.slots() == 0 {
                let mut waited = 0u32;
                while channels.ready_rx.slots() == 0 && waited < 100 {
                    thread::sleep(Duration::from_millis(1));
                    waited += 1;
                }
            }
            if channels.ready_rx.slots() < 2 {
                let mut waited = 0u32;
                while channels.ready_rx.slots() < 2 && waited < 10 {
                    thread::sleep(Duration::from_millis(1));
                    waited += 1;
                }
            } else {
                thread::sleep(Duration::from_millis(1));
            }
        } else {
            thread::sleep(Duration::from_millis(1));
        }

        state.fill_period_zero_alloc(hw_frames, &mut period_buf, &mut channels, &telemetry);
        captured.extend_from_slice(&period_buf);
        simulated_clock_frames = state.stream_frames_written;
        state.publish_clock_and_check_drain(simulated_clock_frames, &telemetry, &events_tx);
    }

    if let Some(mut blk) = state.current_block.take() {
        blk.reset_for_pool();
        let _ = channels.free_tx.push(blk);
    }

    if let Ok(mut guard) = sessions_arc.lock() {
        guard.push(CapturedSession {
            spec,
            adaptation: config.negotiated.adaptation,
            hardware_buffer_frames: hw_frames,
            prefill_zero_bytes: prefill_bytes,
            captured_bytes: captured,
        });
    }

    channels
}
