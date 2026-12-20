//! Lock-free atomic telemetry published by the Audio Render Thread and read by UI/CLI.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

use crate::core::{PlaybackSnapshot, PlaybackState, SignalPathReport, UiError};

#[derive(Default)]
struct TelemetryExtra {
    signal_path: Option<SignalPathReport>,
    last_error: Option<UiError>,
}

/// Cache-friendly atomic telemetry shared across Control, Render, and UI emitters.
///
/// INV-4: The Audio Render Thread ONLY accesses the `Atomic*` fields with wait-free atomic ops
/// and NEVER touches `extra`.
pub struct AtomicTelemetry {
    state: AtomicU8,
    active_track_id: AtomicU64,
    queue_index: AtomicU64,
    queue_len: AtomicU64,
    position_frames: AtomicU64,
    total_frames: AtomicU64,
    xrun_count: AtomicU64,
    generation: AtomicU64,
    peak_l_bits: AtomicU32,
    peak_r_bits: AtomicU32,
    extra: Mutex<TelemetryExtra>,
}

impl AtomicTelemetry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: AtomicU8::new(encode_state(PlaybackState::Stopped)),
            active_track_id: AtomicU64::new(0),
            queue_index: AtomicU64::new(u64::MAX),
            queue_len: AtomicU64::new(0),
            position_frames: AtomicU64::new(0),
            total_frames: AtomicU64::new(0),
            xrun_count: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            peak_l_bits: AtomicU32::new(0),
            peak_r_bits: AtomicU32::new(0),
            extra: Mutex::new(TelemetryExtra::default()),
        }
    }

    // --- RT-safe wait-free methods (called from Audio Render Thread) ---

    #[inline]
    pub fn rt_publish_progress(
        &self,
        track_id: u64,
        position_frames: u64,
        peak_l_bits: u32,
        peak_r_bits: u32,
    ) {
        self.active_track_id.store(track_id, Ordering::Relaxed);
        self.position_frames
            .store(position_frames, Ordering::Relaxed);
        self.peak_l_bits.store(peak_l_bits, Ordering::Relaxed);
        self.peak_r_bits.store(peak_r_bits, Ordering::Relaxed);
    }

    #[inline]
    pub fn rt_inc_xrun(&self) {
        self.xrun_count.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn rt_clear_peaks(&self) {
        self.peak_l_bits.store(0, Ordering::Relaxed);
        self.peak_r_bits.store(0, Ordering::Relaxed);
    }

    // --- Non-RT Control Thread methods ---

    pub fn set_state(&self, state: PlaybackState) {
        self.state.store(encode_state(state), Ordering::Release);
    }

    #[must_use]
    pub fn state(&self) -> PlaybackState {
        decode_state(self.state.load(Ordering::Acquire))
    }

    pub fn set_generation(&self, gen_id: u64) {
        self.generation.store(gen_id, Ordering::Release);
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn set_queue_info(&self, index: Option<usize>, len: usize) {
        self.queue_index
            .store(index.map_or(u64::MAX, |i| i as u64), Ordering::Release);
        self.queue_len.store(len as u64, Ordering::Release);
    }

    pub fn set_track_bounds(&self, track_id: Option<u64>, position_frames: u64, total_frames: u64) {
        self.active_track_id
            .store(track_id.unwrap_or(0), Ordering::Release);
        self.position_frames
            .store(position_frames, Ordering::Release);
        self.total_frames.store(total_frames, Ordering::Release);
    }

    pub fn set_total_frames(&self, total_frames: u64) {
        self.total_frames.store(total_frames, Ordering::Release);
    }

    pub fn set_signal_path(&self, report: Option<SignalPathReport>) {
        if let Ok(mut guard) = self.extra.lock() {
            guard.signal_path = report;
        }
    }

    pub fn set_error(&self, err: Option<UiError>) {
        if let Ok(mut guard) = self.extra.lock() {
            guard.last_error = err;
        }
    }

    pub fn reset_xruns(&self) {
        self.xrun_count.store(0, Ordering::Release);
    }

    /// Take a consistent snapshot for UI IPC or CLI display (called off RT thread).
    #[must_use]
    pub fn snapshot(&self) -> PlaybackSnapshot {
        let track_raw = self.active_track_id.load(Ordering::Acquire);
        let q_idx_raw = self.queue_index.load(Ordering::Acquire);
        let (signal_path, last_error) = match self.extra.lock() {
            Ok(guard) => (guard.signal_path.clone(), guard.last_error.clone()),
            Err(_) => (None, None),
        };

        PlaybackSnapshot {
            state: decode_state(self.state.load(Ordering::Acquire)),
            active_track_id: if track_raw == 0 {
                None
            } else {
                Some(track_raw)
            },
            queue_index: if q_idx_raw == u64::MAX {
                None
            } else {
                Some(q_idx_raw as usize)
            },
            queue_len: self.queue_len.load(Ordering::Acquire) as usize,
            position_frames: self.position_frames.load(Ordering::Acquire),
            total_frames: self.total_frames.load(Ordering::Acquire),
            xrun_count: self.xrun_count.load(Ordering::Acquire),
            peak_l: f32::from_bits(self.peak_l_bits.load(Ordering::Acquire)),
            peak_r: f32::from_bits(self.peak_r_bits.load(Ordering::Acquire)),
            signal_path,
            last_error,
        }
    }
}

impl Default for AtomicTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

const fn encode_state(state: PlaybackState) -> u8 {
    match state {
        PlaybackState::Stopped => 0,
        PlaybackState::Loading => 1,
        PlaybackState::Playing => 2,
        PlaybackState::PausedLocked => 3,
        PlaybackState::PausedReleased => 4,
        PlaybackState::Reconfiguring => 5,
        PlaybackState::DeviceLost => 6,
        PlaybackState::Error => 7,
    }
}

const fn decode_state(val: u8) -> PlaybackState {
    match val {
        0 => PlaybackState::Stopped,
        1 => PlaybackState::Loading,
        2 => PlaybackState::Playing,
        3 => PlaybackState::PausedLocked,
        4 => PlaybackState::PausedReleased,
        5 => PlaybackState::Reconfiguring,
        6 => PlaybackState::DeviceLost,
        _ => PlaybackState::Error,
    }
}
