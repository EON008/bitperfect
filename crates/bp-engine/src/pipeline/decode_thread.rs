//! Dedicated Decode + I/O Thread managing Symphonia decoding, integer packing, and 8s lookahead.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TryRecvError};

use crate::core::{EngineError, FormatAdaptation, StreamSpec, TrackRef, TransportMode};
use crate::decoder::{
    AudioTrackReader, CompressedPrefetchCache, FallbackAdapter, ResolvedMediaBytes,
};
use crate::pipeline::block::{AudioBlock, BlockFlags, DecodeChannels};

/// Commands sent from the Control Thread to the Decode Thread.
#[derive(Debug)]
pub enum DecodeCommand {
    /// Start decoding `track` at `target_frame` targeting negotiated hardware `output_spec`.
    StartDecoding {
        track: TrackRef,
        next_track: Option<TrackRef>,
        output_spec: StreamSpec,
        adaptation: FormatAdaptation,
        allow_lossy_float_to_int: bool,
        target_frame: u64,
        generation: u64,
        ram_preload_cap_bytes: u64,
    },
    /// Resume feeding after a mixed-rate format reconfiguration using the already-preopened reader
    /// (or reopening `track` if needed).
    ContinuePendingNext {
        track: TrackRef,
        next_track: Option<TrackRef>,
        output_spec: StreamSpec,
        adaptation: FormatAdaptation,
        allow_lossy_float_to_int: bool,
        generation: u64,
    },
    /// Update the lookahead next track without disturbing current playback.
    UpdateNextTrack {
        next_track: Option<TrackRef>,
        ram_preload_cap_bytes: u64,
    },
    /// Seek inside the currently active track under a bumped `generation`.
    Seek {
        track: TrackRef,
        output_spec: StreamSpec,
        adaptation: FormatAdaptation,
        allow_lossy_float_to_int: bool,
        target_frame: u64,
        generation: u64,
        ram_preload_cap_bytes: u64,
    },
    /// Pause feeding blocks (on `Stop`, `PausedReleased`, or `DeviceLost`).
    PauseFeed,
    /// Terminate the Decode Thread cleanly.
    Shutdown,
}

/// Notifications emitted by the Decode Thread to the Control Thread.
#[derive(Debug)]
pub enum DecodeEvent {
    /// Track opened and probed; Control should negotiate hardware format and start session.
    TrackProbed {
        track: TrackRef,
        source_spec: StreamSpec,
        source_codec: String,
        source_lossless: bool,
        total_frames: u64,
        transport_mode: TransportMode,
        generation: u64,
    },
    /// Gapless same-spec transition executed inside `ready_rb` under the same `generation`.
    GaplessTransition {
        new_track_id: u64,
        source_spec: StreamSpec,
        source_codec: String,
        source_lossless: bool,
        total_frames: u64,
        transport_mode: TransportMode,
        generation: u64,
    },
    /// Next track requires a hardware format switch (`FORMAT_CHANGE_NEXT` tagged on final block).
    FormatChangePending {
        next_track: TrackRef,
        next_source_spec: StreamSpec,
        next_codec: String,
        next_lossless: bool,
        next_total_frames: u64,
        next_transport_mode: TransportMode,
        generation: u64,
    },
    /// Track encountered a fatal open/decode error.
    Failed {
        track_id: u64,
        generation: u64,
        error: EngineError,
    },
}

struct PreopenedTrack {
    track: TrackRef,
    reader: AudioTrackReader,
}

struct ActiveSession {
    track: TrackRef,
    reader: AudioTrackReader,
    next_track: Option<TrackRef>,
    preopened_next: Option<PreopenedTrack>,
    output_spec: StreamSpec,
    adaptation: FormatAdaptation,
    allow_lossy_float_to_int: bool,
    fallback: Option<FallbackAdapter>,
    generation: u64,
    ram_preload_cap_bytes: u64,
    lookahead_requested: bool,
    paused_for_format_change: bool,
}

fn make_fallback_adapter(
    src: StreamSpec,
    dst: StreamSpec,
    adaptation: FormatAdaptation,
) -> Option<FallbackAdapter> {
    // DoP24 embeds alternating 0x05/0xFA markers over I24P/I24In32 directly in `DsdTrackReader`.
    if adaptation == FormatAdaptation::DoP24 {
        return None;
    }
    let needs_adapt = src.sample_rate != dst.sample_rate
        || src.channels != dst.channels
        || (src.sample_format.is_dsd() && !dst.sample_format.is_dsd());
    if needs_adapt {
        Some(FallbackAdapter::new(src, dst))
    } else {
        None
    }
}

/// Owns the Decode Thread and provides a control channel handle.
pub struct DecodeThreadHandle {
    cmd_tx: Sender<DecodeCommand>,
    prefetch: Arc<CompressedPrefetchCache>,
    current_gen: Arc<AtomicU64>,
    join_handle: Option<JoinHandle<()>>,
}

impl DecodeThreadHandle {
    #[must_use]
    pub fn spawn(
        channels: DecodeChannels,
        events_tx: Sender<DecodeEvent>,
        prefetch: Arc<CompressedPrefetchCache>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let prefetch_worker = Arc::clone(&prefetch);
        let current_gen = Arc::new(AtomicU64::new(1));
        let current_gen_worker = Arc::clone(&current_gen);

        let join_handle = thread::Builder::new()
            .name("bp-decode".to_owned())
            .spawn(move || {
                run_decode_loop(
                    channels,
                    cmd_rx,
                    events_tx,
                    prefetch_worker,
                    current_gen_worker,
                );
            })
            .ok();

        Self {
            cmd_tx,
            prefetch,
            current_gen,
            join_handle,
        }
    }

    pub fn send(&self, cmd: DecodeCommand) -> Result<(), EngineError> {
        self.cmd_tx
            .send(cmd)
            .map_err(|_| EngineError::ChannelClosed)
    }

    pub fn set_ram_cap(&self, cap_bytes: u64) {
        self.prefetch.set_cap_bytes(cap_bytes);
    }

    pub fn publish_generation(&self, gen_id: u64) {
        self.current_gen.store(gen_id, Ordering::Release);
    }
}

impl Drop for DecodeThreadHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(DecodeCommand::Shutdown);
        if let Some(h) = self.join_handle.take() {
            let _ = h.join();
        }
    }
}

/// Request used by Control Thread to synchronously probe a track before `open_session` if needed,
/// or simply wait on `DecodeEvent::TrackProbed`.
pub struct ProbeOutcome {
    pub source_spec: StreamSpec,
    pub source_codec: String,
    pub source_lossless: bool,
    pub total_frames: u64,
    pub transport_mode: TransportMode,
}

/// Synchronously probe a `TrackRef` using the prefetch cache (used on `Loading` before `open_session`).
pub fn probe_track_metadata(
    track: &TrackRef,
    ram_preload_cap_bytes: u64,
    prefetch: &CompressedPrefetchCache,
) -> Result<ProbeOutcome, EngineError> {
    let media = prefetch.resolve_or_load(&track.path, ram_preload_cap_bytes);
    let reader = AudioTrackReader::open(track, media)?;
    Ok(ProbeOutcome {
        source_spec: reader.source_spec(),
        source_codec: reader.source_codec().to_owned(),
        source_lossless: reader.is_lossless(),
        total_frames: reader.total_track_frames(),
        transport_mode: reader.transport_mode(),
    })
}

fn run_decode_loop(
    mut channels: DecodeChannels,
    cmd_rx: Receiver<DecodeCommand>,
    events_tx: Sender<DecodeEvent>,
    prefetch: Arc<CompressedPrefetchCache>,
    current_gen: Arc<AtomicU64>,
) {
    let mut active: Option<ActiveSession> = None;
    let mut stashed_block: Option<AudioBlock> = None;
    let shutdown = AtomicBool::new(false);

    while !shutdown.load(Ordering::Relaxed) {
        // Drain pending commands first; block when idle or paused for format change.
        let should_block = match &active {
            None => true,
            Some(sess) => sess.paused_for_format_change,
        };

        let cmd_opt = if should_block {
            match cmd_rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        } else {
            match cmd_rx.try_recv() {
                Ok(c) => Some(c),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => break,
            }
        };

        if let Some(cmd) = cmd_opt {
            handle_decode_cmd(
                cmd,
                &mut active,
                &events_tx,
                &prefetch,
                &current_gen,
                &shutdown,
            );
            continue;
        }

        let Some(sess) = active.as_mut() else {
            continue;
        };
        if sess.paused_for_format_change {
            continue;
        }

        // Check if current track is approaching EOF (< 8s remaining or short track < 10s) to trigger
        // non-blocking compressed prefetch & next-track open.
        if !sess.lookahead_requested {
            if let Some(next) = &sess.next_track {
                let rem_s = sess.reader.remaining_seconds();
                let total_s = if sess.reader.source_spec().sample_rate > 0 {
                    sess.reader.total_track_frames() as f64
                        / f64::from(sess.reader.source_spec().sample_rate)
                } else {
                    0.0
                };
                if rem_s < 8.0 || total_s < 10.0 {
                    sess.lookahead_requested = true;
                    if !sess.reader.is_same_file(&next.path) {
                        prefetch.request_prefetch(&next.path, sess.ram_preload_cap_bytes);
                    }
                }
            }
        }

        if sess.preopened_next.is_none() && sess.lookahead_requested {
            if let Some(next) = sess.next_track.clone() {
                if !sess.reader.is_same_file(&next.path) && sess.reader.remaining_seconds() < 5.0 {
                    let media = match prefetch.get_cached(&next.path) {
                        Some(shared) => ResolvedMediaBytes::RamPreloaded(shared),
                        None => ResolvedMediaBytes::DiskStreaming,
                    };
                    if let Ok(next_reader) = AudioTrackReader::open(&next, media) {
                        sess.preopened_next = Some(PreopenedTrack {
                            track: next,
                            reader: next_reader,
                        });
                    }
                }
            }
        }

        // Abort decoding immediately if Control bumped generation while we were working.
        if current_gen.load(Ordering::Acquire) != sess.generation {
            sess.paused_for_format_change = true;
            continue;
        }

        // Acquire a free block (reusing any stashed block first) without stalling commands.
        let mut block = match stashed_block.take() {
            Some(b) => b,
            None => match channels.free_rx.pop() {
                Ok(b) => b,
                Err(_) => {
                    if let Ok(cmd) = cmd_rx.recv_timeout(Duration::from_millis(2)) {
                        handle_decode_cmd(
                            cmd,
                            &mut active,
                            &events_tx,
                            &prefetch,
                            &current_gen,
                            &shutdown,
                        );
                    }
                    continue;
                }
            },
        };

        let target_spec = sess.output_spec;
        let max_frames = block.target_frames_for_spec(target_spec);

        let chunk_res = if let Some(adapter) = sess.fallback.as_mut() {
            adapter.read_adapted_chunk(&mut sess.reader, max_frames, &mut block.data)
        } else {
            sess.reader
                .read_next_chunk(
                    target_spec.sample_format,
                    sess.allow_lossy_float_to_int,
                    max_frames,
                    &mut block.data,
                )
                .map(|c| {
                    let fw = c.frames_written;
                    (c, fw)
                })
        };

        let (chunk, src_frames_rep) = match chunk_res {
            Ok(v) => v,
            Err(err) => {
                // Keep block safely in `stashed_block` so the 128-slot pool never leaks!
                block.reset_for_pool();
                stashed_block = Some(block);
                let _ = events_tx.send(DecodeEvent::Failed {
                    track_id: sess.track.id,
                    generation: sess.generation,
                    error: err,
                });
                active = None;
                continue;
            }
        };

        // Re-check generation right before publishing so stale chunks never enter `ready_rb`.
        if current_gen.load(Ordering::Acquire) != sess.generation {
            block.reset_for_pool();
            stashed_block = Some(block);
            sess.paused_for_format_change = true;
            continue;
        }

        if chunk.frames_written == 0 && chunk.reached_track_end {
            block.generation = sess.generation;
            block.track_id = sess.track.id;
            block.spec = target_spec;
            block.start_frame = chunk.track_start_frame;
            block.frame_count = 0;
            block.source_frame_count = 0;
            block.byte_len = 0;
            block.peak_l_bits = 0;
            block.peak_r_bits = 0;
            block.flags = BlockFlags::END_OF_TRACK;

            let transition = advance_to_next_track(sess, &mut block, &events_tx, &prefetch);
            let _ = channels.ready_tx.push(block);
            match transition {
                TransitionOutcome::ContinueSameSpec => {}
                TransitionOutcome::WaitFormatChange => {
                    sess.paused_for_format_change = true;
                }
                TransitionOutcome::QueueFinished => {
                    active = None;
                }
            }
            continue;
        }

        block.generation = sess.generation;
        block.track_id = sess.track.id;
        block.spec = target_spec;
        block.start_frame = chunk.track_start_frame;
        block.frame_count = chunk.frames_written;
        block.source_frame_count = src_frames_rep;
        block.byte_len = chunk.bytes_written;
        block.peak_l_bits = chunk.peak_l_bits;
        block.peak_r_bits = chunk.peak_r_bits;
        block.flags = BlockFlags::empty();

        if chunk.reached_track_end {
            block.flags |= BlockFlags::END_OF_TRACK;
            let transition = advance_to_next_track(sess, &mut block, &events_tx, &prefetch);
            let _ = channels.ready_tx.push(block);
            match transition {
                TransitionOutcome::ContinueSameSpec => {}
                TransitionOutcome::WaitFormatChange => {
                    sess.paused_for_format_change = true;
                }
                TransitionOutcome::QueueFinished => {
                    active = None;
                }
            }
        } else {
            let _ = channels.ready_tx.push(block);
        }
    }
}

enum TransitionOutcome {
    ContinueSameSpec,
    WaitFormatChange,
    QueueFinished,
}

fn advance_to_next_track(
    sess: &mut ActiveSession,
    final_block: &mut AudioBlock,
    events_tx: &Sender<DecodeEvent>,
    prefetch: &CompressedPrefetchCache,
) -> TransitionOutcome {
    let Some(next) = sess.next_track.take() else {
        final_block.flags |= BlockFlags::END_OF_QUEUE;
        return TransitionOutcome::QueueFinished;
    };

    // Fast path: CUE virtual track inside the exact same underlying container.
    if sess.reader.is_same_file(&next.path) {
        if let Err(err) = sess
            .reader
            .retarget_cue_slice(next.start_frame, next.end_frame)
        {
            final_block.flags |= BlockFlags::END_OF_QUEUE;
            let _ = events_tx.send(DecodeEvent::Failed {
                track_id: next.id,
                generation: sess.generation,
                error: err,
            });
            return TransitionOutcome::QueueFinished;
        }
        let spec = sess.reader.source_spec();
        let codec = sess.reader.source_codec().to_owned();
        let lossless = sess.reader.is_lossless();
        let total_frames = sess.reader.total_track_frames();
        let transport_mode = sess.reader.transport_mode();
        sess.track = next.clone();
        sess.lookahead_requested = false;
        sess.fallback = make_fallback_adapter(spec, sess.output_spec, sess.adaptation);
        let _ = events_tx.send(DecodeEvent::GaplessTransition {
            new_track_id: next.id,
            source_spec: spec,
            source_codec: codec,
            source_lossless: lossless,
            total_frames,
            transport_mode,
            generation: sess.generation,
        });
        return TransitionOutcome::ContinueSameSpec;
    }

    let next_reader = if let Some(pre) = sess.preopened_next.take() {
        if pre.track.id == next.id && pre.track.path == next.path {
            pre.reader
        } else {
            let media = prefetch.resolve_or_load(&next.path, sess.ram_preload_cap_bytes);
            match AudioTrackReader::open(&next, media) {
                Ok(r) => r,
                Err(err) => {
                    final_block.flags |= BlockFlags::END_OF_QUEUE;
                    let _ = events_tx.send(DecodeEvent::Failed {
                        track_id: next.id,
                        generation: sess.generation,
                        error: err,
                    });
                    return TransitionOutcome::QueueFinished;
                }
            }
        }
    } else {
        let media = prefetch.resolve_or_load(&next.path, sess.ram_preload_cap_bytes);
        match AudioTrackReader::open(&next, media) {
            Ok(r) => r,
            Err(err) => {
                final_block.flags |= BlockFlags::END_OF_QUEUE;
                let _ = events_tx.send(DecodeEvent::Failed {
                    track_id: next.id,
                    generation: sess.generation,
                    error: err,
                });
                return TransitionOutcome::QueueFinished;
            }
        }
    };

    let current_spec = sess.reader.source_spec();
    let next_spec = next_reader.source_spec();
    let next_codec = next_reader.source_codec().to_owned();
    let next_lossless = next_reader.is_lossless();
    let next_total_frames = next_reader.total_track_frames();
    let next_transport = next_reader.transport_mode();

    if next_spec == current_spec {
        // True gapless: zero silence, zero hardware reset, same generation.
        sess.track = next.clone();
        sess.reader = next_reader;
        sess.lookahead_requested = false;
        sess.fallback = make_fallback_adapter(next_spec, sess.output_spec, sess.adaptation);
        let _ = events_tx.send(DecodeEvent::GaplessTransition {
            new_track_id: next.id,
            source_spec: next_spec,
            source_codec: next_codec,
            source_lossless: next_lossless,
            total_frames: next_total_frames,
            transport_mode: next_transport,
            generation: sess.generation,
        });
        TransitionOutcome::ContinueSameSpec
    } else {
        // Different sample rate/depth/channels -> pause decode feed until Control drains & reopens.
        final_block.flags |= BlockFlags::FORMAT_CHANGE_NEXT;
        sess.preopened_next = Some(PreopenedTrack {
            track: next.clone(),
            reader: next_reader,
        });
        let _ = events_tx.send(DecodeEvent::FormatChangePending {
            next_track: next,
            next_source_spec: next_spec,
            next_codec,
            next_lossless,
            next_total_frames,
            next_transport_mode: next_transport,
            generation: sess.generation,
        });
        TransitionOutcome::WaitFormatChange
    }
}

fn handle_decode_cmd(
    cmd: DecodeCommand,
    active: &mut Option<ActiveSession>,
    events_tx: &Sender<DecodeEvent>,
    prefetch: &CompressedPrefetchCache,
    current_gen: &AtomicU64,
    shutdown: &AtomicBool,
) {
    match cmd {
        DecodeCommand::StartDecoding {
            track,
            next_track,
            output_spec,
            adaptation,
            allow_lossy_float_to_int,
            target_frame,
            generation,
            ram_preload_cap_bytes,
        } => {
            current_gen.store(generation, Ordering::Release);
            let media = prefetch.resolve_or_load(&track.path, ram_preload_cap_bytes);
            match AudioTrackReader::open(&track, media) {
                Ok(mut reader) => {
                    if target_frame > 0 {
                        if let Err(err) = reader.seek_track_relative(target_frame) {
                            let _ = events_tx.send(DecodeEvent::Failed {
                                track_id: track.id,
                                generation,
                                error: err,
                            });
                            *active = None;
                            return;
                        }
                    }
                    let src_spec = reader.source_spec();
                    let _ = events_tx.send(DecodeEvent::TrackProbed {
                        track: track.clone(),
                        source_spec: src_spec,
                        source_codec: reader.source_codec().to_owned(),
                        source_lossless: reader.is_lossless(),
                        total_frames: reader.total_track_frames(),
                        transport_mode: reader.transport_mode(),
                        generation,
                    });
                    let fallback = make_fallback_adapter(src_spec, output_spec, adaptation);
                    *active = Some(ActiveSession {
                        track,
                        reader,
                        next_track,
                        preopened_next: None,
                        output_spec,
                        adaptation,
                        allow_lossy_float_to_int,
                        fallback,
                        generation,
                        ram_preload_cap_bytes,
                        lookahead_requested: false,
                        paused_for_format_change: false,
                    });
                }
                Err(err) => {
                    let _ = events_tx.send(DecodeEvent::Failed {
                        track_id: track.id,
                        generation,
                        error: err,
                    });
                    *active = None;
                }
            }
        }
        DecodeCommand::ContinuePendingNext {
            track,
            next_track,
            output_spec,
            adaptation,
            allow_lossy_float_to_int,
            generation,
        } => {
            current_gen.store(generation, Ordering::Release);
            if let Some(sess) = active.as_mut() {
                if let Some(pre) = sess.preopened_next.take() {
                    if pre.track.id == track.id && pre.track.path == track.path {
                        let fallback = make_fallback_adapter(
                            pre.reader.source_spec(),
                            output_spec,
                            adaptation,
                        );
                        sess.track = track;
                        sess.reader = pre.reader;
                        sess.next_track = next_track;
                        sess.output_spec = output_spec;
                        sess.adaptation = adaptation;
                        sess.allow_lossy_float_to_int = allow_lossy_float_to_int;
                        sess.fallback = fallback;
                        sess.generation = generation;
                        sess.lookahead_requested = false;
                        sess.paused_for_format_change = false;
                        return;
                    }
                }
                let ram_cap = sess.ram_preload_cap_bytes;
                let media = prefetch.resolve_or_load(&track.path, ram_cap);
                match AudioTrackReader::open(&track, media) {
                    Ok(reader) => {
                        let fallback =
                            make_fallback_adapter(reader.source_spec(), output_spec, adaptation);
                        sess.track = track;
                        sess.reader = reader;
                        sess.next_track = next_track;
                        sess.output_spec = output_spec;
                        sess.adaptation = adaptation;
                        sess.allow_lossy_float_to_int = allow_lossy_float_to_int;
                        sess.fallback = fallback;
                        sess.generation = generation;
                        sess.lookahead_requested = false;
                        sess.paused_for_format_change = false;
                    }
                    Err(err) => {
                        let _ = events_tx.send(DecodeEvent::Failed {
                            track_id: track.id,
                            generation,
                            error: err,
                        });
                        *active = None;
                    }
                }
            }
        }
        DecodeCommand::UpdateNextTrack {
            next_track,
            ram_preload_cap_bytes,
        } => {
            if let Some(sess) = active.as_mut() {
                sess.next_track = next_track;
                sess.ram_preload_cap_bytes = ram_preload_cap_bytes;
                sess.preopened_next = None;
                sess.lookahead_requested = false;
            }
        }
        DecodeCommand::Seek {
            track,
            output_spec,
            adaptation,
            allow_lossy_float_to_int,
            target_frame,
            generation,
            ram_preload_cap_bytes,
        } => {
            current_gen.store(generation, Ordering::Release);
            if let Some(sess) = active.as_mut() {
                if sess.track.id == track.id && sess.track.path == track.path {
                    if let Err(err) = sess.reader.seek_track_relative(target_frame) {
                        let _ = events_tx.send(DecodeEvent::Failed {
                            track_id: track.id,
                            generation,
                            error: err,
                        });
                        *active = None;
                        return;
                    }
                    let fallback =
                        make_fallback_adapter(sess.reader.source_spec(), output_spec, adaptation);
                    sess.output_spec = output_spec;
                    sess.adaptation = adaptation;
                    sess.allow_lossy_float_to_int = allow_lossy_float_to_int;
                    sess.fallback = fallback;
                    sess.generation = generation;
                    sess.paused_for_format_change = false;
                    return;
                }
            }
            // Fallback: re-open target track if active session wasn't open.
            handle_decode_cmd(
                DecodeCommand::StartDecoding {
                    track,
                    next_track: None,
                    output_spec,
                    adaptation,
                    allow_lossy_float_to_int,
                    target_frame,
                    generation,
                    ram_preload_cap_bytes,
                },
                active,
                events_tx,
                prefetch,
                current_gen,
                shutdown,
            );
        }
        DecodeCommand::PauseFeed => {
            *active = None;
        }
        DecodeCommand::Shutdown => {
            *active = None;
            shutdown.store(true, Ordering::Release);
        }
    }
}
