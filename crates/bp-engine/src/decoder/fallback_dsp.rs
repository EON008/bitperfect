//! Non-bit-perfect fallback adapter (`DecodeThread` only — strictly never invoked on bit-perfect
//! or lossless zero-padded paths) providing channel remixing, DSD-to-PCM decimation, and windowed
//! sinc sample-rate conversion when explicitly opted into by user output policy.

use std::f64::consts::PI;

use crate::core::{EngineError, SampleFormat, StreamSpec};
use crate::decoder::{AudioTrackReader, DecodedChunk};

/// Stateful zero-steady-state-allocation DSP adapter owned by `DecodeThread` during
/// non-bit-perfect fallback playback (`MixFormat`, channel downmix/upmix, SRC, or DSD->PCM).
pub struct FallbackAdapter {
    src_spec: StreamSpec,
    dst_spec: StreamSpec,
    raw_read_format: SampleFormat,
    raw_bytes: Vec<u8>,
    history_f32: Vec<f32>,
    out_pos_in_buf: f64,
    src_step: f64,
    filter_radius: usize,
    sinc_cutoff: f64,
    reader_eof: bool,
    true_end_frames: usize,
    src_frame_cursor_known: bool,
    src_frame_cursor: f64,
    dc_prev_in: Vec<f32>,
    dc_prev_out: Vec<f32>,
}

impl FallbackAdapter {
    /// Construct a new adapter between `src_spec` and negotiated hardware `dst_spec`.
    #[must_use]
    pub fn new(src_spec: StreamSpec, dst_spec: StreamSpec) -> Self {
        let raw_read_format = if src_spec.sample_format.is_dsd() {
            SampleFormat::DsdRaw
        } else {
            match src_spec.sample_format {
                SampleFormat::I16 => SampleFormat::I16,
                SampleFormat::I24P => SampleFormat::I24P,
                SampleFormat::F32 => SampleFormat::F32,
                _ => SampleFormat::I32,
            }
        };

        let src_rate = src_spec.sample_rate.max(1);
        let dst_rate = dst_spec.sample_rate.max(1);
        let src_step = f64::from(src_rate) / f64::from(dst_rate);
        let filter_radius = if src_rate == dst_rate {
            0
        } else if dst_rate < src_rate {
            ((src_rate as usize / dst_rate as usize).max(1) * 6).clamp(8, 24)
        } else {
            8
        };
        let sinc_cutoff = if dst_rate < src_rate {
            0.45 * (f64::from(dst_rate) / f64::from(src_rate))
        } else {
            0.45
        };

        let dst_ch = usize::from(dst_spec.channels.max(1));
        let history_f32 = if filter_radius > 0 {
            vec![0.0; filter_radius * dst_ch]
        } else {
            Vec::new()
        };

        Self {
            src_spec,
            dst_spec,
            raw_read_format,
            raw_bytes: vec![0u8; 64 * 1024],
            history_f32,
            out_pos_in_buf: filter_radius as f64,
            src_step,
            filter_radius,
            sinc_cutoff,
            reader_eof: false,
            true_end_frames: 0,
            src_frame_cursor_known: false,
            src_frame_cursor: 0.0,
            dc_prev_in: vec![0.0; usize::from(src_spec.channels.max(1))],
            dc_prev_out: vec![0.0; usize::from(src_spec.channels.max(1))],
        }
    }

    /// Decode, adapt, and pack up to `max_out_frames` frames into `out_bytes`, returning
    /// `(DecodedChunk, source_frames_represented)`.
    pub fn read_adapted_chunk(
        &mut self,
        reader: &mut AudioTrackReader,
        max_out_frames: usize,
        out_bytes: &mut [u8],
    ) -> Result<(DecodedChunk, usize), EngineError> {
        let dst_ch = usize::from(self.dst_spec.channels.max(1));
        let dst_bps = self.dst_spec.sample_format.bytes_per_sample();
        let cap_frames = out_bytes.len() / (dst_ch * dst_bps).max(1);
        let target_frames = max_out_frames.min(cap_frames);

        if target_frames == 0 {
            return Ok((
                DecodedChunk {
                    track_start_frame: self.src_frame_cursor.round().max(0.0) as u64,
                    frames_written: 0,
                    bytes_written: 0,
                    peak_l_bits: 0,
                    peak_r_bits: 0,
                    reached_track_end: self.reader_eof && self.history_frames_len() == 0,
                },
                0,
            ));
        }

        let start_cursor_f64 = if self.src_frame_cursor_known {
            self.src_frame_cursor
        } else {
            // Pull initial batch so we learn exact post-seek `track_start_frame`.
            self.pull_more_source(reader)?;
            self.src_frame_cursor
        };

        let mut frames_written = 0usize;
        let mut peak_l = 0.0f32;
        let mut peak_r = 0.0f32;
        let mut reached_track_end = false;

        while frames_written < target_frames {
            let needed_max_idx = (self.out_pos_in_buf.ceil() as usize) + self.filter_radius;
            while self.history_frames_len() <= needed_max_idx && !self.reader_eof {
                self.pull_more_source(reader)?;
            }

            if self.reader_eof && self.out_pos_in_buf >= self.true_end_frames as f64 {
                reached_track_end = true;
                break;
            }

            let avail_frames = self.history_frames_len();
            if avail_frames == 0 {
                reached_track_end = self.reader_eof;
                break;
            }

            let out_frame_off = frames_written * dst_ch * dst_bps;
            if self.filter_radius == 0 {
                // 1:1 sample rate path (channel remix / DSD->PCM / float pack only).
                let idx = (self.out_pos_in_buf as usize).min(avail_frames - 1);
                let src_base = idx * dst_ch;
                for c in 0..dst_ch {
                    let s = self.history_f32[src_base + c].clamp(-1.0, 1.0);
                    update_peak(c, dst_ch, s, &mut peak_l, &mut peak_r);
                    let pos = out_frame_off + c * dst_bps;
                    write_f32_to_target(
                        s,
                        self.dst_spec.sample_format,
                        &mut out_bytes[pos..pos + dst_bps],
                    );
                }
            } else {
                let center = self.out_pos_in_buf;
                let center_floor = center.floor() as isize;
                let r = self.filter_radius as isize;
                let min_idx = 0isize;
                let max_idx = (avail_frames as isize) - 1;

                for c in 0..dst_ch {
                    let mut sum = 0.0f64;
                    let mut wsum = 0.0f64;
                    for k in -r..=r {
                        let sample_idx = (center_floor + k).clamp(min_idx, max_idx) as usize;
                        let dist = (center - (center_floor + k) as f64).abs();
                        let w = windowed_sinc(dist, self.sinc_cutoff, self.filter_radius as f64);
                        sum += f64::from(self.history_f32[sample_idx * dst_ch + c]) * w;
                        wsum += w;
                    }
                    let val = if wsum.abs() > 1e-12 {
                        (sum / wsum) as f32
                    } else {
                        0.0
                    }
                    .clamp(-1.0, 1.0);
                    update_peak(c, dst_ch, val, &mut peak_l, &mut peak_r);
                    let pos = out_frame_off + c * dst_bps;
                    write_f32_to_target(
                        val,
                        self.dst_spec.sample_format,
                        &mut out_bytes[pos..pos + dst_bps],
                    );
                }
            }

            frames_written += 1;
            self.out_pos_in_buf += self.src_step;
            self.src_frame_cursor += self.src_step;
        }

        // Evict fully consumed prefix while preserving `filter_radius` left lookback samples.
        let keep_floor = (self.out_pos_in_buf.floor() as usize).saturating_sub(self.filter_radius);
        if keep_floor > 0 {
            let drain_floats = (keep_floor * dst_ch).min(self.history_f32.len());
            self.history_f32.drain(..drain_floats);
            self.out_pos_in_buf -= keep_floor as f64;
            self.true_end_frames = self.true_end_frames.saturating_sub(keep_floor);
        }

        if self.reader_eof && self.out_pos_in_buf >= self.true_end_frames as f64 {
            reached_track_end = true;
        }

        let start_src = start_cursor_f64.round().max(0.0) as u64;
        let end_src = self.src_frame_cursor.round().max(0.0) as u64;
        let src_frames_rep = usize::try_from(end_src.saturating_sub(start_src)).unwrap_or(0);

        Ok((
            DecodedChunk {
                track_start_frame: start_src,
                frames_written,
                bytes_written: frames_written * dst_ch * dst_bps,
                peak_l_bits: peak_l.clamp(0.0, 1.0).to_bits(),
                peak_r_bits: peak_r.clamp(0.0, 1.0).to_bits(),
                reached_track_end,
            },
            src_frames_rep.max(usize::from(frames_written > 0)),
        ))
    }

    fn history_frames_len(&self) -> usize {
        let dst_ch = usize::from(self.dst_spec.channels.max(1));
        self.history_f32.len() / dst_ch
    }

    fn pull_more_source(&mut self, reader: &mut AudioTrackReader) -> Result<(), EngineError> {
        let chunk =
            reader.read_next_chunk(self.raw_read_format, true, 1024, &mut self.raw_bytes)?;
        if !self.src_frame_cursor_known {
            self.src_frame_cursor = chunk.track_start_frame as f64;
            self.src_frame_cursor_known = true;
        }

        let src_ch = usize::from(self.src_spec.channels.max(1));
        let dst_ch = usize::from(self.dst_spec.channels.max(1));
        let src_bps = self.raw_read_format.bytes_per_sample();

        if chunk.frames_written > 0 {
            let mut ch_scratch = [0.0f32; 16];
            let safe_src_ch = src_ch.min(ch_scratch.len());
            for f in 0..chunk.frames_written {
                let frame_off = f * src_ch * src_bps;
                for c in 0..safe_src_ch {
                    let s_off = frame_off + c * src_bps;
                    let raw_slice = &self.raw_bytes[s_off..s_off + src_bps];
                    let sample = if self.raw_read_format == SampleFormat::DsdRaw {
                        let dec = decode_dsd16_to_f32(raw_slice[0], raw_slice[1]);
                        // Gentle 1st-order DC block (~3 Hz at 176.4 kHz) cleans asymmetric SDM offsets.
                        let y = dec - self.dc_prev_in[c] + 0.9995 * self.dc_prev_out[c];
                        self.dc_prev_in[c] = dec;
                        self.dc_prev_out[c] = y;
                        (y * 1.25).clamp(-1.0, 1.0)
                    } else {
                        read_sample_f32(raw_slice, self.raw_read_format)
                    };
                    ch_scratch[c] = sample;
                }
                push_remixed_frame(&ch_scratch[..safe_src_ch], dst_ch, &mut self.history_f32);
            }
        }

        if chunk.reached_track_end {
            self.reader_eof = true;
            self.true_end_frames = self.history_frames_len();
            if self.filter_radius > 0 {
                let pad_len = self.filter_radius * dst_ch;
                self.history_f32
                    .extend(std::iter::repeat_n(0.0f32, pad_len));
            }
        }

        Ok(())
    }
}

#[inline]
fn decode_dsd16_to_f32(b0: u8, b1: u8) -> f32 {
    // 16 bits in `[b0, b1]`; `0x69` (`4` ones per byte) maps identically to `0.0`.
    let ones = (b0.count_ones() + b1.count_ones()) as f32;
    (ones * 2.0 - 16.0) / 16.0
}

#[inline]
fn read_sample_f32(src: &[u8], fmt: SampleFormat) -> f32 {
    match fmt {
        SampleFormat::I16 => {
            let s = i16::from_le_bytes([src[0], src[1]]);
            f32::from(s) / 32_768.0
        }
        SampleFormat::I24P | SampleFormat::DoP24 => {
            let s32 = ((i32::from(src[2] as i8)) << 24)
                | (i32::from(src[1]) << 16)
                | (i32::from(src[0]) << 8);
            (s32 >> 8) as f32 / 8_388_608.0
        }
        SampleFormat::I24In32 => {
            let s32 = i32::from_le_bytes([src[0], src[1], src[2], src[3]]);
            (s32 >> 8) as f32 / 8_388_608.0
        }
        SampleFormat::I32 => {
            let s32 = i32::from_le_bytes([src[0], src[1], src[2], src[3]]);
            (s32 as f64 / 2_147_483_648.0) as f32
        }
        SampleFormat::F32 => f32::from_le_bytes([src[0], src[1], src[2], src[3]]).clamp(-1.0, 1.0),
        SampleFormat::DsdRaw => 0.0,
    }
}

#[inline]
fn write_f32_to_target(val: f32, target: SampleFormat, dst: &mut [u8]) {
    let clamped = val.clamp(-1.0, 1.0);
    match target {
        SampleFormat::F32 => {
            dst.copy_from_slice(&clamped.to_le_bytes());
        }
        SampleFormat::I32 => {
            let s = (f64::from(clamped) * 2_147_483_647.0)
                .round()
                .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            dst.copy_from_slice(&s.to_le_bytes());
        }
        SampleFormat::I24In32 | SampleFormat::DoP24 => {
            let s24 = (f64::from(clamped) * 8_388_607.0)
                .round()
                .clamp(-8_388_608.0, 8_388_607.0) as i32;
            dst.copy_from_slice(&(s24 << 8).to_le_bytes());
        }
        SampleFormat::I24P => {
            let s24 = (f64::from(clamped) * 8_388_607.0)
                .round()
                .clamp(-8_388_608.0, 8_388_607.0) as i32;
            let le = s24.to_le_bytes();
            dst.copy_from_slice(&le[..3]);
        }
        SampleFormat::I16 => {
            let s16 = (f64::from(clamped) * 32_767.0)
                .round()
                .clamp(-32_768.0, 32_767.0) as i16;
            dst.copy_from_slice(&s16.to_le_bytes());
        }
        SampleFormat::DsdRaw => {
            dst.fill(0x69);
        }
    }
}

#[inline]
fn push_remixed_frame(src: &[f32], dst_ch: usize, out: &mut Vec<f32>) {
    let sc = src.len();
    if sc == dst_ch {
        out.extend_from_slice(src);
        return;
    }

    // First compute stereo pair `(l, r)` for clean downmix/upmix.
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
    let (l, r) = match sc {
        0 => (0.0, 0.0),
        1 => (src[0], src[0]),
        2 | 3 => (src[0], src[1]),
        4 => (
            (inv_sqrt2 * src[0] + 0.5 * src[2]).clamp(-1.0, 1.0),
            (inv_sqrt2 * src[1] + 0.5 * src[3]).clamp(-1.0, 1.0),
        ),
        5 | 6 => {
            // 5.1 SMPTE order: FL(0), FR(1), FC(2), LFE(3), BL(4), BR(5)
            let fc = src[2] * inv_sqrt2;
            let l_mix = (0.65 * (src[0] + fc + 0.5 * src[4])).clamp(-1.0, 1.0);
            let r_mix = (0.65 * (src[1] + fc + 0.5 * src[5])).clamp(-1.0, 1.0);
            (l_mix, r_mix)
        }
        _ => {
            // 7.1+ SMPTE order: FL(0), FR(1), FC(2), LFE(3), BL(4), BR(5), SL(6), SR(7)
            let fc = src[2] * inv_sqrt2;
            let l_mix = (0.58 * (src[0] + fc + 0.5 * src[4] + 0.5 * src[6])).clamp(-1.0, 1.0);
            let r_mix = (0.58 * (src[1] + fc + 0.5 * src[5] + 0.5 * src[7])).clamp(-1.0, 1.0);
            (l_mix, r_mix)
        }
    };

    match dst_ch {
        1 => out.push(0.5 * (l + r)),
        2 => {
            out.push(l);
            out.push(r);
        }
        n => {
            for c in 0..n {
                if let Some(&val) = src.get(c) {
                    out.push(val);
                } else if c == 0 {
                    out.push(l);
                } else if c == 1 {
                    out.push(r);
                } else {
                    out.push(0.0);
                }
            }
        }
    }
}

#[inline]
fn windowed_sinc(dist: f64, cutoff: f64, radius: f64) -> f64 {
    if dist >= radius {
        return 0.0;
    }
    let sinc = if dist < 1e-8 {
        1.0
    } else {
        let x = 2.0 * PI * cutoff * dist;
        x.sin() / x
    };
    // Blackman window over `[-radius, +radius]`.
    let n = (dist / radius + 1.0) * 0.5;
    let w = 0.42 - 0.5 * (2.0 * PI * n).cos() + 0.08 * (4.0 * PI * n).cos();
    sinc * w
}

#[inline]
fn update_peak(ch_idx: usize, total_ch: usize, val: f32, peak_l: &mut f32, peak_r: &mut f32) {
    let mag = val.abs();
    if ch_idx == 0 {
        if mag > *peak_l {
            *peak_l = mag;
        }
        if total_ch == 1 && mag > *peak_r {
            *peak_r = mag;
        }
    } else if ch_idx == 1 && mag > *peak_r {
        *peak_r = mag;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::core::TrackRef;
    use crate::decoder::CompressedPrefetchCache;
    use crate::verify::fixtures::{encode_dsf_stereo, encode_wav_pcm, generate_counter_pcm};
    use std::fs::File;
    use std::io::Write;

    #[test]
    fn fallback_adapter_resamples_downmixes_and_decimates_dsd() {
        let dir = std::env::temp_dir().join(format!("bp_fb_dsp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);

        // 1. 5.1 96k I24P WAV -> 48k Stereo F32
        let src_spec = StreamSpec::new(96_000, SampleFormat::I24P, 6);
        let dst_spec = StreamSpec::new(48_000, SampleFormat::F32, 2);
        let pcm = generate_counter_pcm(src_spec, 0, 2400);
        let wav_path = dir.join("51_96k.wav");
        let mut f = File::create(&wav_path).expect("wav");
        f.write_all(&encode_wav_pcm(src_spec, &pcm))
            .expect("write wav");

        let cache = CompressedPrefetchCache::new(16 * 1024 * 1024);
        let tr = TrackRef::from_path(1, &wav_path);
        let mut reader =
            AudioTrackReader::open(&tr, cache.resolve_or_load(&wav_path, 0)).expect("open wav");
        let mut adapter = FallbackAdapter::new(src_spec, dst_spec);
        let mut buf = vec![0u8; 64 * 1024];
        let mut total_out = 0usize;
        loop {
            let (chunk, _) = adapter
                .read_adapted_chunk(&mut reader, 1024, &mut buf)
                .expect("read");
            total_out += chunk.frames_written;
            if chunk.reached_track_end {
                break;
            }
        }
        // 2400 frames at 96k -> ~1200 frames at 48k
        assert!((1190..=1210).contains(&total_out), "got {total_out}");

        // 2. DSD64 Stereo DSF -> 48k Stereo I16
        let dsf_bytes = encode_dsf_stereo(2_822_400, &vec![[0xA5u8, 0x5Au8, 0xA5u8, 0x5Au8]; 4096]);
        let dsf_path = dir.join("dsd64.dsf");
        let mut df = File::create(&dsf_path).expect("dsf");
        df.write_all(&dsf_bytes).expect("write dsf");

        let tr_d = TrackRef::from_path(2, &dsf_path);
        let mut dreader =
            AudioTrackReader::open(&tr_d, cache.resolve_or_load(&dsf_path, 0)).expect("open dsf");
        let dst_pcm = StreamSpec::new(48_000, SampleFormat::I16, 2);
        let mut dadapter = FallbackAdapter::new(dreader.source_spec(), dst_pcm);
        let mut out_dsd_frames = 0usize;
        loop {
            let (chunk, _) = dadapter
                .read_adapted_chunk(&mut dreader, 1024, &mut buf)
                .expect("read dsd");
            out_dsd_frames += chunk.frames_written;
            if chunk.reached_track_end {
                break;
            }
        }
        assert!(out_dsd_frames > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
