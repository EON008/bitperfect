//! Control Thread state machine: single source of truth for playback lifecycle, queue,
//! pause auto-release, mixed-rate switching, and device hot-plug recovery.

use std::collections::VecDeque;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select, tick};

use crate::core::{
    AudioDeviceInfo, EngineCommand, EngineConfig, EngineError, FormatAdaptation, OutputBackendInfo,
    OutputModePreference, OutputPolicy, PlaybackSnapshot, PlaybackState, SampleFormat,
    SignalPathReport, SignalVerdict, StreamSpec, TrackRef, TransportMode, VolumeMode,
};
use crate::decoder::CompressedPrefetchCache;
use crate::output::traits::{
    AudioOutput, DeviceEvent, NegotiatedFormat, OutputSession, RenderEvent, SessionConfig,
};
use crate::pipeline::block::{RenderChannels, allocate_block_pool};
use crate::pipeline::decode_thread::{
    DecodeCommand, DecodeEvent, DecodeThreadHandle, probe_track_metadata,
};
use crate::pipeline::telemetry::AtomicTelemetry;

#[derive(Debug)]
struct PendingFormatChange {
    next_track: TrackRef,
    next_source_spec: StreamSpec,
    next_codec: String,
    next_lossless: bool,
    next_total_frames: u64,
    next_transport_mode: TransportMode,
    generation: u64,
}

#[derive(Debug)]
struct PendingGaplessTrack {
    track_id: u64,
    source_spec: StreamSpec,
    source_codec: String,
    source_lossless: bool,
    total_frames: u64,
    transport_mode: TransportMode,
}

struct ControlState {
    output: Box<dyn AudioOutput>,
    session: Option<Box<dyn OutputSession>>,
    render_channels: Option<RenderChannels>,
    decode: DecodeThreadHandle,
    prefetch: Arc<CompressedPrefetchCache>,
    telemetry: Arc<AtomicTelemetry>,
    render_events_tx: Sender<RenderEvent>,
    config: EngineConfig,
    selected_device_id: Option<String>,
    active_device: Option<AudioDeviceInfo>,
    queue: Vec<TrackRef>,
    current_index: usize,
    generation: u64,
    state: PlaybackState,
    paused_at_frame: u64,
    paused_locked_since: Option<Instant>,
    active_track_total_frames: u64,
    active_reported_track_id: u64,
    active_negotiated: Option<NegotiatedFormat>,
    pending_format_change: Option<PendingFormatChange>,
    pending_drain_gen: Option<u64>,
    pending_gapless: VecDeque<PendingGaplessTrack>,
    lost_device_id: Option<String>,
    resume_frame_on_recover: u64,
}

/// Public handle to control and observe a running `bp-engine` instance.
#[derive(Clone)]
pub struct EngineHandle {
    cmd_tx: Sender<EngineCommand>,
    telemetry: Arc<AtomicTelemetry>,
}

impl EngineHandle {
    pub fn send(&self, cmd: EngineCommand) -> Result<(), EngineError> {
        self.cmd_tx
            .send(cmd)
            .map_err(|_| EngineError::ChannelClosed)
    }

    #[must_use]
    pub fn snapshot(&self) -> PlaybackSnapshot {
        self.telemetry.snapshot()
    }

    #[must_use]
    pub fn telemetry(&self) -> Arc<AtomicTelemetry> {
        Arc::clone(&self.telemetry)
    }
}

/// Owns the Control Thread and shuts down all engine threads cleanly on `Drop`.
pub struct AudioEngine {
    handle: EngineHandle,
    control_join: Option<JoinHandle<()>>,
}

impl AudioEngine {
    /// Start the headless engine with the provided `AudioOutput` backend and optional external
    /// `DeviceEvent` receiver (e.g., from `IMMNotificationClient`).
    #[must_use]
    pub fn start(
        output: Box<dyn AudioOutput>,
        device_events_rx: Receiver<DeviceEvent>,
        initial_config: EngineConfig,
    ) -> Self {
        let telemetry = Arc::new(AtomicTelemetry::new());
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (decode_events_tx, decode_events_rx) = crossbeam_channel::unbounded();
        let (render_events_tx, render_events_rx) = crossbeam_channel::unbounded();

        let placeholder_spec = StreamSpec::new(44_100, SampleFormat::I16, 2);
        let (decode_channels, render_channels) = allocate_block_pool(placeholder_spec);
        let prefetch = Arc::new(CompressedPrefetchCache::new(
            initial_config.ram_preload_cap_bytes,
        ));
        let decode =
            DecodeThreadHandle::spawn(decode_channels, decode_events_tx, Arc::clone(&prefetch));

        let telemetry_ctrl = Arc::clone(&telemetry);
        let control_join = thread::Builder::new()
            .name("bp-control".to_owned())
            .spawn(move || {
                let mut ctx = ControlState {
                    output,
                    session: None,
                    render_channels: Some(render_channels),
                    decode,
                    prefetch,
                    telemetry: telemetry_ctrl,
                    render_events_tx,
                    config: initial_config,
                    selected_device_id: None,
                    active_device: None,
                    queue: Vec::new(),
                    current_index: 0,
                    generation: 1,
                    state: PlaybackState::Stopped,
                    paused_at_frame: 0,
                    paused_locked_since: None,
                    active_track_total_frames: 0,
                    active_reported_track_id: 0,
                    active_negotiated: None,
                    pending_format_change: None,
                    pending_drain_gen: None,
                    pending_gapless: VecDeque::new(),
                    lost_device_id: None,
                    resume_frame_on_recover: 0,
                };
                run_control_loop(
                    &mut ctx,
                    &cmd_rx,
                    &decode_events_rx,
                    &render_events_rx,
                    &device_events_rx,
                );
            })
            .ok();

        Self {
            handle: EngineHandle { cmd_tx, telemetry },
            control_join,
        }
    }

    #[must_use]
    pub fn handle(&self) -> EngineHandle {
        self.handle.clone()
    }

    #[must_use]
    pub fn snapshot(&self) -> PlaybackSnapshot {
        self.handle.snapshot()
    }

    /// Gracefully shut down Render, Decode, Prefetch, and Control threads.
    pub fn shutdown(mut self) {
        let _ = self.handle.cmd_tx.send(EngineCommand::Shutdown);
        if let Some(h) = self.control_join.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        let _ = self.handle.cmd_tx.send(EngineCommand::Shutdown);
        if let Some(h) = self.control_join.take() {
            let _ = h.join();
        }
    }
}

fn run_control_loop(
    ctx: &mut ControlState,
    cmd_rx: &Receiver<EngineCommand>,
    decode_events_rx: &Receiver<DecodeEvent>,
    render_events_rx: &Receiver<RenderEvent>,
    device_events_rx: &Receiver<DeviceEvent>,
) {
    let housekeep = tick(Duration::from_millis(50));

    loop {
        select! {
            recv(cmd_rx) -> msg => {
                match msg {
                    Ok(EngineCommand::Shutdown) | Err(_) => {
                        teardown_to_stopped(ctx);
                        let _ = ctx.decode.send(DecodeCommand::Shutdown);
                        break;
                    }
                    Ok(cmd) => handle_engine_command(ctx, cmd),
                }
            }
            recv(decode_events_rx) -> msg => {
                if let Ok(ev) = msg {
                    handle_decode_event(ctx, ev);
                }
            }
            recv(render_events_rx) -> msg => {
                if let Ok(ev) = msg {
                    handle_render_event(ctx, ev);
                }
            }
            recv(device_events_rx) -> msg => {
                if let Ok(ev) = msg {
                    handle_device_event(ctx, ev);
                }
            }
            recv(housekeep) -> _ => {
                run_housekeeping(ctx);
            }
        }
    }
}

fn handle_engine_command(ctx: &mut ControlState, cmd: EngineCommand) {
    match cmd {
        EngineCommand::SetQueue {
            tracks,
            start_index,
        } => {
            if matches!(
                ctx.state,
                PlaybackState::Playing | PlaybackState::PausedLocked | PlaybackState::Reconfiguring
            ) {
                teardown_to_stopped(ctx);
            }
            ctx.queue = tracks;
            ctx.current_index = if ctx.queue.is_empty() {
                0
            } else {
                start_index.min(ctx.queue.len() - 1)
            };
            ctx.paused_at_frame = 0;
            ctx.telemetry.set_queue_info(
                if ctx.queue.is_empty() {
                    None
                } else {
                    Some(ctx.current_index)
                },
                ctx.queue.len(),
            );
            if let Some(t) = ctx.queue.get(ctx.current_index) {
                ctx.telemetry.set_track_bounds(Some(t.id), 0, 0);
            } else {
                ctx.telemetry.set_track_bounds(None, 0, 0);
            }
        }
        EngineCommand::UpdateQueueOrder {
            tracks,
            current_index,
        } => {
            ctx.queue = tracks;
            ctx.current_index = if ctx.queue.is_empty() {
                0
            } else {
                current_index.min(ctx.queue.len() - 1)
            };
            ctx.telemetry.set_queue_info(
                if ctx.queue.is_empty() {
                    None
                } else {
                    Some(ctx.current_index)
                },
                ctx.queue.len(),
            );
            let next_track = ctx.queue.get(ctx.current_index + 1).cloned();
            let _ = ctx.decode.send(DecodeCommand::UpdateNextTrack {
                next_track,
                ram_preload_cap_bytes: ctx.config.ram_preload_cap_bytes,
            });
        }
        EngineCommand::Play => {
            start_playback_at(ctx, ctx.current_index, 0);
        }
        EngineCommand::Pause {
            release_immediately,
        } => {
            if ctx.state == PlaybackState::Playing {
                if let Some(sess) = ctx.session.as_mut() {
                    match sess.pause_locked() {
                        Ok((track_id, frame)) => {
                            sync_queue_to_track_id(ctx, track_id);
                            ctx.paused_at_frame = frame;
                            ctx.paused_locked_since = Some(Instant::now());
                            set_state(ctx, PlaybackState::PausedLocked);
                            ctx.telemetry.set_track_bounds(
                                Some(track_id),
                                frame,
                                ctx.active_track_total_frames,
                            );
                            if release_immediately || ctx.config.pause_release_delay_ms == Some(0) {
                                release_paused_device(ctx);
                            }
                        }
                        Err(err) => enter_error(ctx, err),
                    }
                }
            } else if ctx.state == PlaybackState::PausedLocked && release_immediately {
                release_paused_device(ctx);
            }
        }
        EngineCommand::Resume => match ctx.state {
            PlaybackState::PausedLocked => {
                if let Some(sess) = ctx.session.as_mut() {
                    match sess.resume_locked() {
                        Ok(()) => {
                            ctx.paused_locked_since = None;
                            set_state(ctx, PlaybackState::Playing);
                        }
                        Err(err) => enter_error(ctx, err),
                    }
                }
            }
            PlaybackState::PausedReleased => {
                let resume_frame = ctx.paused_at_frame;
                start_playback_at(ctx, ctx.current_index, resume_frame);
            }
            PlaybackState::Stopped | PlaybackState::Error if !ctx.queue.is_empty() => {
                let target = if ctx.state == PlaybackState::Error {
                    ctx.paused_at_frame
                } else {
                    0
                };
                start_playback_at(ctx, ctx.current_index, target);
            }
            _ => {}
        },
        EngineCommand::Stop => {
            teardown_to_stopped(ctx);
        }
        EngineCommand::Next => {
            if ctx.current_index + 1 < ctx.queue.len() {
                start_playback_at(ctx, ctx.current_index + 1, 0);
            } else {
                teardown_to_stopped(ctx);
            }
        }
        EngineCommand::Previous => {
            let target_idx = ctx.current_index.saturating_sub(1);
            start_playback_at(ctx, target_idx, 0);
        }
        EngineCommand::Seek { target_frame } => {
            perform_seek(ctx, target_frame);
        }
        EngineCommand::SelectDevice { device_id, policy } => {
            let should_restart = matches!(ctx.state, PlaybackState::Playing | PlaybackState::Error);
            let resume_frame = if ctx.state == PlaybackState::Playing {
                ctx.telemetry.snapshot().position_frames
            } else {
                ctx.paused_at_frame
            };
            ctx.selected_device_id = device_id;
            ctx.config.output_policy = policy;
            if should_restart && !ctx.queue.is_empty() {
                start_playback_at(ctx, ctx.current_index, resume_frame);
            }
        }
        EngineCommand::SetConfig(mut cfg) => {
            cfg.clock_lock_silence_ms = cfg.clock_lock_silence_ms.min(300);
            ctx.decode.set_ram_cap(cfg.ram_preload_cap_bytes);
            let should_retry_error = ctx.state == PlaybackState::Error && !ctx.queue.is_empty();
            ctx.config = cfg;
            if should_retry_error {
                start_playback_at(ctx, ctx.current_index, ctx.paused_at_frame);
            }
        }
        EngineCommand::SetHardwareVolumeDb(db) => {
            if let Some(neg) = &ctx.active_negotiated {
                if neg.adaptation == FormatAdaptation::DoP24
                    || neg.output_spec.sample_format.is_dsd()
                    || neg.requested_spec.sample_format.is_dsd()
                {
                    ctx.telemetry
                        .set_error(Some(EngineError::DoPVolumeLocked.to_ui_error()));
                    return;
                }
            }
            ctx.config.output_policy.hardware_volume_db = db;
            if ctx.config.output_policy.allow_hardware_volume {
                if let Some(sess) = ctx.session.as_mut() {
                    if let Err(err) = sess.set_hardware_volume_db(db) {
                        ctx.telemetry.set_error(Some(err.to_ui_error()));
                    }
                }
            }
        }
        EngineCommand::Shutdown => {}
    }
}

fn start_playback_at(ctx: &mut ControlState, index: usize, target_frame: u64) {
    let Some(track) = ctx.queue.get(index).cloned() else {
        teardown_to_stopped(ctx);
        return;
    };

    // Release any existing session cleanly and recover `RenderChannels`.
    teardown_session_only(ctx);

    ctx.current_index = index;
    ctx.paused_at_frame = target_frame;
    ctx.pending_format_change = None;
    ctx.pending_drain_gen = None;
    ctx.pending_gapless.clear();
    ctx.paused_locked_since = None;
    ctx.lost_device_id = None;
    ctx.telemetry.set_error(None);
    ctx.telemetry.set_queue_info(Some(index), ctx.queue.len());
    set_state(ctx, PlaybackState::Loading);

    let probe = match probe_track_metadata(&track, ctx.config.ram_preload_cap_bytes, &ctx.prefetch)
    {
        Ok(p) => p,
        Err(err) => {
            enter_error(ctx, err);
            return;
        }
    };

    let next_track = ctx.queue.get(index + 1).cloned();
    open_pipeline_with_policy_fallback(
        ctx,
        OpenPipelineArgs {
            track,
            next_track,
            source_spec: probe.source_spec,
            source_codec: probe.source_codec,
            source_lossless: probe.source_lossless,
            total_frames: probe.total_frames,
            transport_mode: probe.transport_mode,
            target_frame,
            prefer_continue_pending: false,
        },
    );
}

fn perform_seek(ctx: &mut ControlState, target_frame: u64) {
    let Some(track) = ctx.queue.get(ctx.current_index).cloned() else {
        return;
    };

    if ctx.state == PlaybackState::PausedReleased || ctx.state == PlaybackState::Stopped {
        ctx.paused_at_frame = target_frame;
        ctx.telemetry
            .set_track_bounds(Some(track.id), target_frame, ctx.active_track_total_frames);
        return;
    }

    let Some(neg) = ctx.active_negotiated.clone() else {
        return;
    };

    ctx.generation = ctx.generation.wrapping_add(1).max(1);
    let new_gen = ctx.generation;
    ctx.telemetry.set_generation(new_gen);
    ctx.decode.publish_generation(new_gen);
    ctx.pending_gapless.clear();
    ctx.pending_format_change = None;
    ctx.pending_drain_gen = None;

    if let Some(sess) = ctx.session.as_mut() {
        if let Err(err) = sess.flush_stale_blocks(new_gen) {
            enter_error(ctx, err);
            return;
        }
    } else if let Some(rc) = ctx.render_channels.as_mut() {
        rc.flush_stale(new_gen);
    }

    let allow_lossy_float_to_int = !ctx
        .telemetry
        .snapshot()
        .signal_path
        .is_some_and(|s| s.source_lossless)
        || neg.adaptation == FormatAdaptation::LossyToPcm;
    if let Err(err) = ctx.decode.send(DecodeCommand::Seek {
        track: track.clone(),
        output_spec: neg.output_spec,
        adaptation: neg.adaptation,
        allow_lossy_float_to_int,
        target_frame,
        generation: new_gen,
        ram_preload_cap_bytes: ctx.config.ram_preload_cap_bytes,
    }) {
        enter_error(ctx, err);
        return;
    }

    ctx.paused_at_frame = target_frame;
    ctx.telemetry
        .set_track_bounds(Some(track.id), target_frame, ctx.active_track_total_frames);
}

fn handle_decode_event(ctx: &mut ControlState, ev: DecodeEvent) {
    match ev {
        DecodeEvent::TrackProbed { .. } => {}
        DecodeEvent::GaplessTransition {
            new_track_id,
            source_spec,
            source_codec,
            source_lossless,
            total_frames,
            transport_mode,
            generation,
        } => {
            if generation != ctx.generation {
                return;
            }
            ctx.pending_gapless.push_back(PendingGaplessTrack {
                track_id: new_track_id,
                source_spec,
                source_codec,
                source_lossless,
                total_frames,
                transport_mode,
            });
            // Keep Decode Thread's lookahead updated for track N+2!
            if let Some(pos) = ctx.queue.iter().position(|t| t.id == new_track_id) {
                let next_after = ctx.queue.get(pos + 1).cloned();
                let _ = ctx.decode.send(DecodeCommand::UpdateNextTrack {
                    next_track: next_after,
                    ram_preload_cap_bytes: ctx.config.ram_preload_cap_bytes,
                });
            }
        }
        DecodeEvent::FormatChangePending {
            next_track,
            next_source_spec,
            next_codec,
            next_lossless,
            next_total_frames,
            next_transport_mode,
            generation,
        } => {
            if generation != ctx.generation {
                return;
            }
            ctx.pending_format_change = Some(PendingFormatChange {
                next_track,
                next_source_spec,
                next_codec,
                next_lossless,
                next_total_frames,
                next_transport_mode,
                generation,
            });
            try_complete_format_change(ctx);
        }
        DecodeEvent::Failed {
            track_id: _,
            generation,
            error,
        } => {
            if generation == ctx.generation {
                enter_error(ctx, error);
            }
        }
    }
}

fn handle_render_event(ctx: &mut ControlState, ev: RenderEvent) {
    match ev {
        RenderEvent::DrainComplete {
            generation,
            ended_track_id: _,
            format_change_next,
            queue_ended,
        } => {
            if generation != ctx.generation {
                return;
            }
            if queue_ended {
                teardown_to_stopped(ctx);
            } else if format_change_next {
                ctx.pending_drain_gen = Some(generation);
                try_complete_format_change(ctx);
            }
        }
        RenderEvent::DeviceLost { error } => {
            let snap = ctx.telemetry.snapshot();
            ctx.resume_frame_on_recover = snap.position_frames;
            ctx.lost_device_id = ctx.active_device.as_ref().map(|d| d.id.clone());
            teardown_session_only(ctx);
            ctx.telemetry.set_error(Some(error.to_ui_error()));
            set_state(ctx, PlaybackState::DeviceLost);
        }
        RenderEvent::SessionError { error } => {
            enter_error(ctx, error);
        }
    }
}

fn try_complete_format_change(ctx: &mut ControlState) {
    let Some(drain_gen) = ctx.pending_drain_gen else {
        return;
    };
    let Some(pending) = ctx.pending_format_change.as_ref() else {
        return;
    };
    if pending.generation != drain_gen || drain_gen != ctx.generation {
        return;
    }

    let Some(pending) = ctx.pending_format_change.take() else {
        return;
    };
    ctx.pending_drain_gen = None;

    set_state(ctx, PlaybackState::Reconfiguring);

    // Tear down old `IAudioClient` session and recover `RenderChannels`.
    if let Some(sess) = ctx.session.take() {
        sess.signal_stop();
        match sess.close_and_join() {
            Ok(ch) => ctx.render_channels = Some(ch),
            Err(err) => {
                enter_error(ctx, err);
                return;
            }
        }
    }

    if let Some(pos) = ctx.queue.iter().position(|t| t.id == pending.next_track.id) {
        ctx.current_index = pos;
    }
    let next_after = ctx.queue.get(ctx.current_index + 1).cloned();
    open_pipeline_with_policy_fallback(
        ctx,
        OpenPipelineArgs {
            track: pending.next_track,
            next_track: next_after,
            source_spec: pending.next_source_spec,
            source_codec: pending.next_codec,
            source_lossless: pending.next_lossless,
            total_frames: pending.next_total_frames,
            transport_mode: pending.next_transport_mode,
            target_frame: 0,
            prefer_continue_pending: true,
        },
    );
}

struct OpenPipelineArgs {
    track: TrackRef,
    next_track: Option<TrackRef>,
    source_spec: StreamSpec,
    source_codec: String,
    source_lossless: bool,
    total_frames: u64,
    transport_mode: TransportMode,
    target_frame: u64,
    prefer_continue_pending: bool,
}

fn candidate_policies(policy: &OutputPolicy, _is_dsd: bool) -> Vec<OutputPolicy> {
    let mut list = vec![policy.clone()];
    if policy.mode == OutputModePreference::ExclusiveEvent {
        let mut poll = policy.clone();
        poll.mode = OutputModePreference::ExclusivePoll;
        list.push(poll);
    }
    if policy.allow_shared_fallback && policy.mode != OutputModePreference::SharedFallback {
        let mut shared = policy.clone();
        shared.mode = OutputModePreference::SharedFallback;
        list.push(shared);
    }
    list
}

fn is_retryable_mode_error(err: &EngineError, allow_shared: bool) -> bool {
    matches!(
        err,
        EngineError::UnsupportedHardwareFormat { .. }
            | EngineError::InvalidDevicePeriod
            | EngineError::ComError { .. }
    ) || (allow_shared
        && matches!(
            err,
            EngineError::ExclusiveModeNotAllowed
                | EngineError::DeviceInUse
                | EngineError::InvalidState { .. }
        ))
}

fn open_pipeline_with_policy_fallback(ctx: &mut ControlState, args: OpenPipelineArgs) {
    let device = match ctx
        .output
        .resolve_device_id(ctx.selected_device_id.as_deref())
    {
        Ok(d) => d,
        Err(err) => {
            enter_error(ctx, err);
            return;
        }
    };

    let policies = candidate_policies(
        &ctx.config.output_policy,
        args.source_spec.sample_format.is_dsd(),
    );
    let mut last_err: Option<EngineError> = None;

    for (attempt_idx, policy) in policies.iter().enumerate() {
        let negotiated = match ctx.output.negotiate_format(
            &device.id,
            args.source_spec,
            args.source_lossless,
            policy,
        ) {
            Ok(n) => n,
            Err(err) => {
                let retryable = is_retryable_mode_error(&err, policy.allow_shared_fallback);
                last_err = Some(err);
                if retryable {
                    continue;
                }
                break;
            }
        };

        ctx.generation = ctx.generation.wrapping_add(1).max(1);
        let gen_id = ctx.generation;
        ctx.telemetry.set_generation(gen_id);
        ctx.decode.publish_generation(gen_id);

        if let Some(rc) = ctx.render_channels.as_mut() {
            rc.flush_stale(gen_id);
        }

        let allow_lossy_float_to_int =
            !args.source_lossless || negotiated.adaptation == FormatAdaptation::LossyToPcm;
        let cmd = if args.prefer_continue_pending && attempt_idx == 0 {
            DecodeCommand::ContinuePendingNext {
                track: args.track.clone(),
                next_track: args.next_track.clone(),
                output_spec: negotiated.output_spec,
                adaptation: negotiated.adaptation,
                allow_lossy_float_to_int,
                generation: gen_id,
            }
        } else {
            DecodeCommand::StartDecoding {
                track: args.track.clone(),
                next_track: args.next_track.clone(),
                output_spec: negotiated.output_spec,
                adaptation: negotiated.adaptation,
                allow_lossy_float_to_int,
                target_frame: args.target_frame,
                generation: gen_id,
                ram_preload_cap_bytes: ctx.config.ram_preload_cap_bytes,
            }
        };

        if let Err(err) = ctx.decode.send(cmd) {
            enter_error(ctx, err);
            return;
        }

        wait_for_initial_block(ctx.render_channels.as_ref(), Duration::from_millis(40));

        let volume_mode = compute_volume_mode(&negotiated, policy);
        let Some(channels) = ctx.render_channels.take() else {
            enter_error(
                ctx,
                EngineError::InvalidState {
                    message: "RenderChannels missing before open_session".to_owned(),
                },
            );
            return;
        };

        let sess_cfg = SessionConfig {
            device_id: device.id.clone(),
            device_name: device.name.clone(),
            negotiated: negotiated.clone(),
            latency_tier: ctx.config.latency_tier,
            clock_lock_silence_ms: ctx.config.clock_lock_silence_ms,
            volume_mode,
            generation: gen_id,
            initial_track_id: args.track.id,
            initial_track_start_frame: args.target_frame,
            initial_total_frames: args.total_frames,
        };

        match ctx.output.open_session(
            sess_cfg,
            channels,
            Arc::clone(&ctx.telemetry),
            ctx.render_events_tx.clone(),
        ) {
            Ok(sess) => {
                let hw_frames = sess.hardware_buffer_frames();
                let report = build_signal_path_report(
                    &args.source_codec,
                    args.source_lossless,
                    args.source_spec,
                    args.transport_mode,
                    &negotiated,
                    volume_mode,
                    &device.name,
                    hw_frames,
                );
                ctx.active_device = Some(device);
                ctx.active_negotiated = Some(negotiated);
                ctx.active_track_total_frames = args.total_frames;
                ctx.active_reported_track_id = args.track.id;
                ctx.telemetry
                    .set_queue_info(Some(ctx.current_index), ctx.queue.len());
                ctx.telemetry.set_track_bounds(
                    Some(args.track.id),
                    args.target_frame,
                    args.total_frames,
                );
                ctx.telemetry.set_signal_path(Some(report));
                ctx.session = Some(sess);
                set_state(ctx, PlaybackState::Playing);
                return;
            }
            Err((err, recovered_channels)) => {
                ctx.render_channels = Some(recovered_channels);
                let _ = ctx.decode.send(DecodeCommand::PauseFeed);
                let retryable = is_retryable_mode_error(&err, policy.allow_shared_fallback);
                last_err = Some(err);
                if retryable {
                    continue;
                }
                break;
            }
        }
    }

    if let Some(err) = last_err {
        enter_error(ctx, err);
    }
}

fn handle_device_event(ctx: &mut ControlState, ev: DeviceEvent) {
    match ev {
        DeviceEvent::Removed(id)
        | DeviceEvent::StateChanged {
            device_id: id,
            active: false,
        } => {
            let matches_active = ctx.active_device.as_ref().is_some_and(|d| d.id == id);
            if matches_active
                && matches!(
                    ctx.state,
                    PlaybackState::Playing | PlaybackState::PausedLocked
                )
            {
                let snap = ctx.telemetry.snapshot();
                ctx.resume_frame_on_recover = snap.position_frames;
                ctx.lost_device_id = Some(id);
                teardown_session_only(ctx);
                ctx.telemetry
                    .set_error(Some(EngineError::DeviceInvalidated.to_ui_error()));
                set_state(ctx, PlaybackState::DeviceLost);
            }
        }
        DeviceEvent::Added(id)
        | DeviceEvent::StateChanged {
            device_id: id,
            active: true,
        } => {
            if ctx.state == PlaybackState::DeviceLost {
                let target_matches = ctx.lost_device_id.as_ref().is_none_or(|lost| lost == &id);
                if target_matches {
                    let resume_frame = ctx.resume_frame_on_recover;
                    start_playback_at(ctx, ctx.current_index, resume_frame);
                }
            }
        }
        DeviceEvent::DefaultRenderChanged(maybe_id) => {
            if ctx.selected_device_id.is_none()
                && let Some(new_def_id) = maybe_id
            {
                let already_on_new = ctx
                    .active_device
                    .as_ref()
                    .is_some_and(|d| d.id == new_def_id);
                if matches!(
                    ctx.state,
                    PlaybackState::Playing | PlaybackState::PausedLocked
                ) && !already_on_new
                {
                    let resume_frame = ctx.telemetry.snapshot().position_frames;
                    start_playback_at(ctx, ctx.current_index, resume_frame);
                } else if ctx.state == PlaybackState::DeviceLost {
                    let resume_frame = ctx.resume_frame_on_recover;
                    start_playback_at(ctx, ctx.current_index, resume_frame);
                } else if ctx.state == PlaybackState::Error && !ctx.queue.is_empty() {
                    start_playback_at(ctx, ctx.current_index, ctx.paused_at_frame);
                }
            }
        }
    }
}

fn run_housekeeping(ctx: &mut ControlState) {
    // 1. Check `PausedLocked` -> `PausedReleased` auto-release timer.
    if ctx.state == PlaybackState::PausedLocked {
        if let (Some(delay_ms), Some(since)) =
            (ctx.config.pause_release_delay_ms, ctx.paused_locked_since)
        {
            if since.elapsed() >= Duration::from_millis(delay_ms) {
                release_paused_device(ctx);
            }
        }
    }

    // 2. Sync UI `SignalPathReport` & queue index right when the DAC audibly enters a
    //    gaplessly transitioned track.
    if ctx.state == PlaybackState::Playing && !ctx.pending_gapless.is_empty() {
        let snap = ctx.telemetry.snapshot();
        if let Some(audible_id) = snap.active_track_id {
            if audible_id != ctx.active_reported_track_id {
                while let Some(front) = ctx.pending_gapless.pop_front() {
                    if front.track_id == audible_id {
                        ctx.active_reported_track_id = audible_id;
                        ctx.active_track_total_frames = front.total_frames;
                        sync_queue_to_track_id(ctx, audible_id);
                        ctx.telemetry.set_total_frames(front.total_frames);
                        if let (Some(neg), Some(dev)) = (&ctx.active_negotiated, &ctx.active_device)
                        {
                            let vol = compute_volume_mode(neg, &ctx.config.output_policy);
                            let hw_frames = ctx
                                .session
                                .as_ref()
                                .map_or(0, |s| s.hardware_buffer_frames());
                            let report = build_signal_path_report(
                                &front.source_codec,
                                front.source_lossless,
                                front.source_spec,
                                front.transport_mode,
                                neg,
                                vol,
                                &dev.name,
                                hw_frames,
                            );
                            ctx.telemetry.set_signal_path(Some(report));
                        }
                        break;
                    }
                }
            }
        }
    }
}

fn release_paused_device(ctx: &mut ControlState) {
    teardown_session_only(ctx);
    ctx.paused_locked_since = None;
    set_state(ctx, PlaybackState::PausedReleased);
}

fn teardown_session_only(ctx: &mut ControlState) {
    let _ = ctx.decode.send(DecodeCommand::PauseFeed);
    if let Some(sess) = ctx.session.take() {
        sess.signal_stop();
        if let Ok(ch) = sess.close_and_join() {
            ctx.render_channels = Some(ch);
        }
    }
    if let Some(rc) = ctx.render_channels.as_mut() {
        rc.flush_stale(u64::MAX);
    }
}

fn teardown_to_stopped(ctx: &mut ControlState) {
    teardown_session_only(ctx);
    ctx.pending_format_change = None;
    ctx.pending_drain_gen = None;
    ctx.pending_gapless.clear();
    ctx.paused_locked_since = None;
    ctx.paused_at_frame = 0;
    ctx.active_reported_track_id = 0;
    ctx.active_track_total_frames = 0;
    let active_id = ctx.queue.get(ctx.current_index).map(|t| t.id);
    ctx.telemetry.set_track_bounds(active_id, 0, 0);
    set_state(ctx, PlaybackState::Stopped);
}

fn enter_error(ctx: &mut ControlState, err: EngineError) {
    teardown_session_only(ctx);
    ctx.telemetry.set_signal_path(None);
    ctx.telemetry.set_error(Some(err.to_ui_error()));
    set_state(ctx, PlaybackState::Error);
}

fn set_state(ctx: &mut ControlState, next: PlaybackState) {
    ctx.state = next;
    ctx.telemetry.set_state(next);
}

fn sync_queue_to_track_id(ctx: &mut ControlState, track_id: u64) {
    if let Some(pos) = ctx.queue.iter().position(|t| t.id == track_id) {
        ctx.current_index = pos;
        ctx.telemetry.set_queue_info(Some(pos), ctx.queue.len());
    }
}

fn wait_for_initial_block(channels: Option<&RenderChannels>, max_wait: Duration) {
    let Some(rc) = channels else {
        return;
    };
    let start = Instant::now();
    while rc.ready_rx.slots() == 0 && start.elapsed() < max_wait {
        thread::sleep(Duration::from_millis(1));
    }
    // Give DecodeThread a brief window to push a second block if the first seek packet was tiny.
    let tail_wait = Duration::from_millis(5).min(max_wait.saturating_sub(start.elapsed()));
    let tail_start = Instant::now();
    while rc.ready_rx.slots() < 2 && tail_start.elapsed() < tail_wait {
        thread::sleep(Duration::from_millis(1));
    }
}

fn compute_volume_mode(neg: &NegotiatedFormat, policy: &OutputPolicy) -> VolumeMode {
    // INV-6: DoP24 / native DSD forces LockedUnity unconditionally.
    if neg.adaptation == FormatAdaptation::DoP24
        || neg.output_spec.sample_format.is_dsd()
        || neg.requested_spec.sample_format.is_dsd()
    {
        return VolumeMode::LockedUnity;
    }
    if policy.allow_hardware_volume && neg.supports_hardware_volume {
        VolumeMode::HardwareEndpointDb(policy.hardware_volume_db)
    } else {
        VolumeMode::LockedUnity
    }
}

#[allow(clippy::too_many_arguments)]
fn build_signal_path_report(
    source_codec: &str,
    source_lossless: bool,
    source_spec: StreamSpec,
    transport_mode: TransportMode,
    negotiated: &NegotiatedFormat,
    volume_mode: VolumeMode,
    device_name: &str,
    hardware_buffer_frames: u32,
) -> SignalPathReport {
    let mut reasons = negotiated.non_bitperfect_reasons.clone();
    if !source_lossless {
        reasons.push(format!("Lossy source codec ({source_codec})"));
    }
    if negotiated.backend == OutputBackendInfo::WasapiShared {
        reasons.push("Windows WASAPI Shared mixer active".to_owned());
    }

    let verdict = if !reasons.is_empty() {
        SignalVerdict::NonBitPerfect { reasons }
    } else {
        match negotiated.adaptation {
            FormatAdaptation::Direct | FormatAdaptation::DoP24 => SignalVerdict::BitPerfect,
            FormatAdaptation::ZeroPadded { .. } => SignalVerdict::LosslessZeroPadded,
            FormatAdaptation::LossyToPcm => SignalVerdict::NonBitPerfect {
                reasons: vec!["Float/lossy conversion active".to_owned()],
            },
        }
    };

    SignalPathReport {
        verdict,
        source_codec: source_codec.to_owned(),
        source_lossless,
        source_spec,
        output_spec: negotiated.output_spec,
        transport_mode,
        format_adaptation: negotiated.adaptation,
        output_backend: negotiated.backend,
        volume_mode,
        device_name: device_name.to_owned(),
        hardware_buffer_frames,
    }
}
