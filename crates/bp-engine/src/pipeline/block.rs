//! Pre-allocated `AudioBlock` pool (`128 x 128 KiB = 16 MiB`) and RT stream-to-track position map.

use bitflags::bitflags;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::core::StreamSpec;

/// Fixed count of pre-allocated `AudioBlock` slots circulating through `ready_rb` / `free_rb`.
pub const TOTAL_POOL_BLOCKS: usize = 128;

/// Fixed byte capacity per `AudioBlock` (`128 KiB`).
pub const AUDIO_BLOCK_CAPACITY_BYTES: usize = 131_072;

bitflags! {
    /// Frame-aligned metadata flags traveling atomically with each `AudioBlock`.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct BlockFlags: u8 {
        /// Final block belonging to `track_id`.
        const END_OF_TRACK       = 0b0001;
        /// Next track requires a different `StreamSpec`; drain DAC completely and reconfigure.
        const FORMAT_CHANGE_NEXT = 0b0010;
        /// Queue exhausted after this block; drain DAC completely and transition to `Stopped`.
        const END_OF_QUEUE       = 0b0100;
        /// Digital zero silence padding block (`clock_lock_silence_ms`).
        const SILENCE_PAD        = 0b1000;
    }
}

/// Fixed-capacity frame-aligned audio transport unit shared across the dual-SPSC pool.
#[derive(Debug)]
pub struct AudioBlock {
    pub generation: u64,
    pub track_id: u64,
    pub spec: StreamSpec,
    /// Track-relative frame offset of frame 0 in `data`.
    pub start_frame: u64,
    /// Number of valid interleaved audio frames currently in `data`.
    pub frame_count: usize,
    /// Number of source-track frames represented by this block (equals `frame_count` when 1:1).
    pub source_frame_count: usize,
    /// Valid byte count (`frame_count * spec.block_align()`).
    pub byte_len: usize,
    /// UI-only integer peak bits (`f32::to_bits`).
    pub peak_l_bits: u32,
    pub peak_r_bits: u32,
    pub flags: BlockFlags,
    /// Heap buffer allocated once on engine initialization (`AUDIO_BLOCK_CAPACITY_BYTES`).
    pub data: Box<[u8]>,
}

impl AudioBlock {
    /// Allocate a single empty slot with fixed capacity.
    #[must_use]
    pub fn new_empty(placeholder_spec: StreamSpec) -> Self {
        Self {
            generation: 0,
            track_id: 0,
            spec: placeholder_spec,
            start_frame: 0,
            frame_count: 0,
            source_frame_count: 0,
            byte_len: 0,
            peak_l_bits: 0,
            peak_r_bits: 0,
            flags: BlockFlags::empty(),
            data: vec![0u8; AUDIO_BLOCK_CAPACITY_BYTES].into_boxed_slice(),
        }
    }

    /// Clear metadata before returning a spent block back into `free_rb`.
    pub fn reset_for_pool(&mut self) {
        self.generation = 0;
        self.track_id = 0;
        self.start_frame = 0;
        self.frame_count = 0;
        self.source_frame_count = 0;
        self.byte_len = 0;
        self.peak_l_bits = 0;
        self.peak_r_bits = 0;
        self.flags = BlockFlags::empty();
    }

    /// Target frames per block for `spec` (~50 ms chunks capped cleanly within `data.len()`).
    #[must_use]
    pub fn target_frames_for_spec(&self, spec: StreamSpec) -> usize {
        let block_align = spec.block_align().max(1);
        let max_fit = self.data.len() / block_align;
        let target_50ms = (spec.sample_rate as usize / 20).max(1024);
        target_50ms.min(max_fit).max(1)
    }

    /// Active valid slice of interleaved audio bytes.
    #[must_use]
    pub fn valid_bytes(&self) -> &[u8] {
        &self.data[..self.byte_len]
    }
}

/// Decode-side ownership of the dual-SPSC pool.
pub struct DecodeChannels {
    pub free_rx: Consumer<AudioBlock>,
    pub ready_tx: Producer<AudioBlock>,
}

/// Render-side ownership of the dual-SPSC pool (always returned on session close or open error).
pub struct RenderChannels {
    pub ready_rx: Consumer<AudioBlock>,
    pub free_tx: Producer<AudioBlock>,
}

impl RenderChannels {
    /// Construct an empty placeholder pair (used strictly as a panic-free unwind fallback).
    #[must_use]
    pub fn empty() -> Self {
        let (free_tx, _) = RingBuffer::<AudioBlock>::new(0);
        let (_, ready_rx) = RingBuffer::<AudioBlock>::new(0);
        Self { ready_rx, free_tx }
    }

    /// Drain all queued blocks with `generation < min_gen` back into `free_tx`.
    /// Because Control bumps/flushes before issuing the next-generation `Seek`, any stale blocks
    /// are returned cleanly without dropping fresh blocks (if a newer block is ever encountered,
    /// its generation is preserved or caller must flush before advancing Decode).
    pub fn flush_stale(&mut self, min_gen: u64) -> usize {
        let mut flushed = 0usize;
        while let Ok(mut block) = self.ready_rx.pop() {
            if block.generation < min_gen {
                block.reset_for_pool();
                let _ = self.free_tx.push(block);
                flushed += 1;
            } else {
                // Control flushes before sending the `min_gen` DecodeCommand, so reaching this
                // branch only happens on shutdown/stop with `min_gen = u64::MAX`.
                block.reset_for_pool();
                let _ = self.free_tx.push(block);
                flushed += 1;
            }
        }
        flushed
    }
}

/// Pre-allocate the entire `128 × 128 KiB` (`16 MiB`) `AudioBlock` pool once at engine startup.
#[must_use]
pub fn allocate_block_pool(placeholder_spec: StreamSpec) -> (DecodeChannels, RenderChannels) {
    let (mut free_tx, free_rx) = RingBuffer::<AudioBlock>::new(TOTAL_POOL_BLOCKS);
    let (ready_tx, ready_rx) = RingBuffer::<AudioBlock>::new(TOTAL_POOL_BLOCKS);

    for _ in 0..TOTAL_POOL_BLOCKS {
        let block = AudioBlock::new_empty(placeholder_spec);
        let _ = free_tx.push(block);
    }

    (
        DecodeChannels { free_rx, ready_tx },
        RenderChannels { ready_rx, free_tx },
    )
}

/// Single contiguous track segment pushed into the WASAPI endpoint hardware buffer.
#[derive(Clone, Copy, Debug, Default)]
pub struct StreamSegment {
    pub valid: bool,
    pub stream_frame_start: u64,
    pub stream_frame_end: u64,
    pub track_id: u64,
    pub track_start_frame: u64,
    pub track_frame_count: u64,
    pub peak_l_bits: u32,
    pub peak_r_bits: u32,
}

/// Fixed-size zero-allocation ring on the Render Thread mapping `IAudioClock` stream frames
/// back to exact DAC-audible `(track_id, track_frame)` across gapless boundaries and seeks.
pub struct StreamPositionMap {
    entries: [StreamSegment; 32],
    len: usize,
    head: usize,
}

impl StreamPositionMap {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: [StreamSegment {
                valid: false,
                stream_frame_start: 0,
                stream_frame_end: 0,
                track_id: 0,
                track_start_frame: 0,
                track_frame_count: 0,
                peak_l_bits: 0,
                peak_r_bits: 0,
            }; 32],
            len: 0,
            head: 0,
        }
    }

    /// Record a 1:1 span of real audio frames written at `[stream_frame_start, stream_frame_start + frames)`.
    pub fn record_audio(
        &mut self,
        stream_frame_start: u64,
        frames: u64,
        track_id: u64,
        track_start_frame: u64,
        peak_l_bits: u32,
        peak_r_bits: u32,
    ) {
        self.record_audio_span(
            stream_frame_start,
            frames,
            track_id,
            track_start_frame,
            frames,
            peak_l_bits,
            peak_r_bits,
        );
    }

    /// Record a span of output frames mapping to `track_frame_count` source track frames.
    #[allow(clippy::too_many_arguments)]
    pub fn record_audio_span(
        &mut self,
        stream_frame_start: u64,
        frames: u64,
        track_id: u64,
        track_start_frame: u64,
        track_frame_count: u64,
        peak_l_bits: u32,
        peak_r_bits: u32,
    ) {
        if frames == 0 {
            return;
        }
        if self.len > 0 {
            let last_idx = (self.head + self.len - 1) % self.entries.len();
            let last = &mut self.entries[last_idx];
            let expected_track_frame = last.track_start_frame + last.track_frame_count;
            if last.valid
                && last.track_id == track_id
                && last.stream_frame_end == stream_frame_start
                && expected_track_frame == track_start_frame
            {
                last.stream_frame_end = stream_frame_start + frames;
                last.track_frame_count += track_frame_count;
                last.peak_l_bits = peak_l_bits;
                last.peak_r_bits = peak_r_bits;
                return;
            }
        }

        let seg = StreamSegment {
            valid: true,
            stream_frame_start,
            stream_frame_end: stream_frame_start + frames,
            track_id,
            track_start_frame,
            track_frame_count,
            peak_l_bits,
            peak_r_bits,
        };

        if self.len < self.entries.len() {
            let idx = (self.head + self.len) % self.entries.len();
            self.entries[idx] = seg;
            self.len += 1;
        } else {
            self.entries[self.head] = seg;
            self.head = (self.head + 1) % self.entries.len();
        }
    }

    /// Resolve which `(track_id, track_frame, peak_l, peak_r)` the DAC is currently clocking out.
    pub fn resolve(&mut self, dac_stream_frame: u64) -> Option<(u64, u64, u32, u32)> {
        // Retire segments fully behind `dac_stream_frame` while keeping the active/last one.
        while self.len > 1 {
            let first = self.entries[self.head];
            if first.stream_frame_end <= dac_stream_frame {
                self.head = (self.head + 1) % self.entries.len();
                self.len -= 1;
            } else {
                break;
            }
        }

        for i in 0..self.len {
            let seg = self.entries[(self.head + i) % self.entries.len()];
            if !seg.valid {
                continue;
            }
            if dac_stream_frame < seg.stream_frame_start {
                return Some((seg.track_id, seg.track_start_frame, 0, 0));
            }
            if dac_stream_frame < seg.stream_frame_end {
                let offset_out = dac_stream_frame - seg.stream_frame_start;
                let out_len = (seg.stream_frame_end - seg.stream_frame_start).max(1);
                let track_offset = if seg.track_frame_count == out_len {
                    offset_out
                } else {
                    ((u128::from(offset_out) * u128::from(seg.track_frame_count))
                        / u128::from(out_len)) as u64
                };
                return Some((
                    seg.track_id,
                    seg.track_start_frame + track_offset,
                    seg.peak_l_bits,
                    seg.peak_r_bits,
                ));
            }
        }

        if self.len > 0 {
            let last = self.entries[(self.head + self.len - 1) % self.entries.len()];
            let track_end = last.track_start_frame + last.track_frame_count;
            return Some((last.track_id, track_end, 0, 0));
        }

        None
    }
}

impl Default for StreamPositionMap {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::core::SampleFormat;

    #[test]
    fn pool_allocates_exact_128_blocks_and_conserves_ownership() {
        let spec = StreamSpec::new(44_100, SampleFormat::I16, 2);
        let (mut dec, mut ren) = allocate_block_pool(spec);

        let mut popped = Vec::new();
        while let Ok(b) = dec.free_rx.pop() {
            assert_eq!(b.data.len(), AUDIO_BLOCK_CAPACITY_BYTES);
            popped.push(b);
        }
        assert_eq!(popped.len(), TOTAL_POOL_BLOCKS);

        for mut b in popped {
            b.generation = 1;
            dec.ready_tx.push(b).expect("push ready");
        }

        let flushed = ren.flush_stale(2);
        assert_eq!(flushed, TOTAL_POOL_BLOCKS);
        assert_eq!(dec.free_rx.slots(), TOTAL_POOL_BLOCKS);
    }

    #[test]
    fn stream_position_map_tracks_gapless_and_silence_offset() {
        let mut map = StreamPositionMap::new();
        // 4800 frames of prefill/clock-lock silence precede Track 1 (44100 frames) and Track 2.
        map.record_audio(4_800, 22_050, 1, 0, 11, 12);
        map.record_audio(26_850, 22_050, 1, 22_050, 13, 14);
        map.record_audio(48_900, 44_100, 2, 0, 21, 22);

        assert_eq!(map.resolve(0), Some((1, 0, 0, 0)));
        assert_eq!(map.resolve(4_800), Some((1, 0, 13, 14)));
        assert_eq!(map.resolve(30_000), Some((1, 25_200, 13, 14)));
        assert_eq!(map.resolve(49_000), Some((2, 100, 21, 22)));
    }
}
