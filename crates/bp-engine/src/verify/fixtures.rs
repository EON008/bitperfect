//! Deterministic synthetic audio fixtures (WAV + verbatim FLAC) and SHA-256 reference hashing.

use sha2::{Digest, Sha256};

use crate::core::{SampleFormat, StreamSpec};

/// Test signal waveforms used by Level 1 bit-exactness verification (`verification-and-testing.md` §2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestVectorKind {
    FullScaleExtremes,
    WalkingOnes,
    LsbToggleTrain,
    ChannelDistinctPrbs15,
}

impl TestVectorKind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::FullScaleExtremes => "full_scale_extremes",
            Self::WalkingOnes => "walking_ones",
            Self::LsbToggleTrain => "lsb_toggle_train",
            Self::ChannelDistinctPrbs15 => "channel_distinct_prbs15",
        }
    }
}

/// Compute lowercase hex SHA-256 digest of a raw PCM byte stream.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Generate raw interleaved little-endian reference PCM bytes for `(kind, spec, frames)`.
#[must_use]
pub fn generate_reference_pcm(kind: TestVectorKind, spec: StreamSpec, frames: usize) -> Vec<u8> {
    let ch = spec.channels as usize;
    let bps = spec.sample_format.bytes_per_sample();
    let mut out = Vec::with_capacity(frames * ch * bps);

    for f in 0..frames {
        for c in 0..ch {
            match spec.sample_format {
                SampleFormat::I16 => {
                    let s = sample_i16(kind, f, c);
                    out.extend_from_slice(&s.to_le_bytes());
                }
                SampleFormat::I24P => {
                    let s = sample_s24(kind, f, c);
                    let le = s.to_le_bytes();
                    out.extend_from_slice(&le[..3]);
                }
                SampleFormat::I24In32 => {
                    let s = sample_s24(kind, f, c) << 8;
                    out.extend_from_slice(&s.to_le_bytes());
                }
                SampleFormat::I32 => {
                    let s = sample_i32(kind, f, c);
                    out.extend_from_slice(&s.to_le_bytes());
                }
                SampleFormat::F32 => {
                    let s = sample_f32(kind, f, c);
                    out.extend_from_slice(&s.to_le_bytes());
                }
                SampleFormat::DoP24 | SampleFormat::DsdRaw => {}
            }
        }
    }
    out
}

/// Generate a continuous monotonic phase-locked counter signal split across tracks for gapless
/// continuity verification.
#[must_use]
pub fn generate_counter_pcm(spec: StreamSpec, start_frame: u64, frames: usize) -> Vec<u8> {
    let ch = spec.channels as usize;
    let mut out = Vec::with_capacity(frames * ch * spec.sample_format.bytes_per_sample());
    for f in 0..frames {
        let val = start_frame + f as u64;
        for c in 0..ch {
            match spec.sample_format {
                SampleFormat::I16 => {
                    let s = ((val.wrapping_mul(131) + c as u64 * 17) as i16).wrapping_add(-1000);
                    out.extend_from_slice(&s.to_le_bytes());
                }
                SampleFormat::I24P => {
                    let raw = ((val.wrapping_mul(7919) + c as u64 * 257) & 0x00FF_FFFF) as i32;
                    let signed = (raw << 8) >> 8;
                    out.extend_from_slice(&signed.to_le_bytes()[..3]);
                }
                SampleFormat::I24In32 => {
                    let raw = ((val.wrapping_mul(7919) + c as u64 * 257) & 0x00FF_FFFF) as i32;
                    let signed = ((raw << 8) >> 8) << 8;
                    out.extend_from_slice(&signed.to_le_bytes());
                }
                SampleFormat::I32 => {
                    let s = (val.wrapping_mul(2_654_435_761) + c as u64 * 104_729) as i32;
                    out.extend_from_slice(&s.to_le_bytes());
                }
                SampleFormat::F32 => {
                    let s = (((val + c as u64) % 1024) as f32 / 1024.0) * 2.0 - 1.0;
                    out.extend_from_slice(&s.to_le_bytes());
                }
                SampleFormat::DoP24 | SampleFormat::DsdRaw => {}
            }
        }
    }
    out
}

fn prbs15(seed_offset: usize, step: usize) -> u16 {
    let mut state: u16 = ((seed_offset as u16).wrapping_mul(29) ^ 0x5A5A) & 0x7FFF;
    if state == 0 {
        state = 1;
    }
    let steps = (step % 256) + 1;
    for _ in 0..steps {
        let bit = ((state >> 14) ^ (state >> 13)) & 1;
        state = ((state << 1) | bit) & 0x7FFF;
    }
    state
}

fn sample_i16(kind: TestVectorKind, frame: usize, ch: usize) -> i16 {
    match kind {
        TestVectorKind::FullScaleExtremes => match (frame + ch) % 3 {
            0 => i16::MIN,
            1 => i16::MAX,
            _ => 0,
        },
        TestVectorKind::WalkingOnes => {
            let bit = (frame + ch * 3) % 16;
            (1u16 << bit) as i16
        }
        TestVectorKind::LsbToggleTrain => {
            let base = if ch % 2 == 0 { 0x1234i16 } else { -0x2346i16 };
            if frame % 2 == 0 { base & !1 } else { base | 1 }
        }
        TestVectorKind::ChannelDistinctPrbs15 => {
            let p = prbs15(ch + 1, frame);
            ((p as i32) * 2 - 32767) as i16
        }
    }
}

fn sample_s24(kind: TestVectorKind, frame: usize, ch: usize) -> i32 {
    match kind {
        TestVectorKind::FullScaleExtremes => match (frame + ch) % 3 {
            0 => -8_388_608,
            1 => 8_388_607,
            _ => 0,
        },
        TestVectorKind::WalkingOnes => {
            let bit = (frame + ch * 5) % 24;
            let raw = 1i32 << bit;
            (raw << 8) >> 8
        }
        TestVectorKind::LsbToggleTrain => {
            let base = if ch % 2 == 0 {
                0x0012_3456
            } else {
                -0x0023_4568
            };
            if frame % 2 == 0 { base & !1 } else { base | 1 }
        }
        TestVectorKind::ChannelDistinctPrbs15 => {
            let p = i32::from(prbs15(ch + 7, frame));
            let val = (p << 9) ^ ((ch as i32 + 1) * 0x101);
            (val << 8) >> 8
        }
    }
}

fn sample_i32(kind: TestVectorKind, frame: usize, ch: usize) -> i32 {
    match kind {
        TestVectorKind::FullScaleExtremes => match (frame + ch) % 3 {
            0 => i32::MIN,
            1 => i32::MAX,
            _ => 0,
        },
        TestVectorKind::WalkingOnes => {
            let bit = (frame + ch * 7) % 32;
            (1u32 << bit) as i32
        }
        TestVectorKind::LsbToggleTrain => {
            let base = if ch % 2 == 0 {
                0x1234_5678
            } else {
                -0x2345_678A
            };
            if frame % 2 == 0 { base & !1 } else { base | 1 }
        }
        TestVectorKind::ChannelDistinctPrbs15 => {
            let p = i32::from(prbs15(ch + 13, frame));
            (p << 17) ^ ((ch as i32 + 3) * 0x0101_0101)
        }
    }
}

fn sample_f32(kind: TestVectorKind, frame: usize, ch: usize) -> f32 {
    match kind {
        TestVectorKind::FullScaleExtremes => match (frame + ch) % 3 {
            0 => -1.0,
            1 => 1.0,
            _ => 0.0,
        },
        TestVectorKind::WalkingOnes => {
            let bit = (frame + ch * 3) % 23;
            let val = ((1u32 << bit) as f64) / ((1u32 << 23) as f64);
            val as f32
        }
        TestVectorKind::LsbToggleTrain => {
            let base = if ch % 2 == 0 { 0.25f32 } else { -0.5f32 };
            let bits = base.to_bits() ^ ((frame as u32) & 1);
            f32::from_bits(bits)
        }
        TestVectorKind::ChannelDistinctPrbs15 => {
            let p = f32::from(prbs15(ch + 19, frame));
            (p / 32767.0) * 2.0 - 1.0
        }
    }
}

/// Encode raw little-endian PCM bytes into a standard RIFF WAV (`WAVE_FORMAT_EXTENSIBLE` for
/// 24/32-bit, float, or multichannel; classic PCM header for 16-bit mono/stereo).
#[must_use]
pub fn encode_wav_pcm(spec: StreamSpec, raw_pcm: &[u8]) -> Vec<u8> {
    let block_align = spec.block_align() as u16;
    let bits = spec.sample_format.container_bits();
    let byte_rate = spec.bytes_per_second() as u32;
    let use_extensible = spec.channels > 2 || bits >= 24 || spec.sample_format.is_float();

    let fmt_chunk_size: u32 = if use_extensible { 40 } else { 16 };
    let data_len = raw_pcm.len() as u32;
    let riff_size = 4 + (8 + fmt_chunk_size) + (8 + data_len);

    let mut out = Vec::with_capacity(8 + riff_size as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&fmt_chunk_size.to_le_bytes());

    if use_extensible {
        out.extend_from_slice(&0xFFFEu16.to_le_bytes()); // WAVE_FORMAT_EXTENSIBLE
        out.extend_from_slice(&spec.channels.to_le_bytes());
        out.extend_from_slice(&spec.sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        out.extend_from_slice(&spec.valid_bits_per_sample.to_le_bytes());
        out.extend_from_slice(&spec.channel_mask.to_le_bytes());
        if spec.sample_format.is_float() {
            // KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
            out.extend_from_slice(&[
                0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38,
                0x9B, 0x71,
            ]);
        } else {
            // KSDATAFORMAT_SUBTYPE_PCM
            out.extend_from_slice(&[
                0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38,
                0x9B, 0x71,
            ]);
        }
    } else {
        out.extend_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
        out.extend_from_slice(&spec.channels.to_le_bytes());
        out.extend_from_slice(&spec.sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
    }

    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(raw_pcm);
    out
}

/// Encode 16-bit or 24-bit integer PCM into a valid, spec-compliant native `.flac` container
/// using `SUBFRAME_VERBATIM` frames (deterministic bit-exact FLAC test generator).
#[must_use]
pub fn encode_verbatim_flac(spec: StreamSpec, raw_pcm: &[u8]) -> Vec<u8> {
    let bits_per_sample = match spec.sample_format {
        SampleFormat::I16 => 16u16,
        SampleFormat::I24P => 24u16,
        _ => 16u16,
    };
    let bytes_per_sample = usize::from(bits_per_sample / 8);
    let ch = spec.channels as usize;
    let total_frames = raw_pcm.len() / (ch * bytes_per_sample);

    let mut out = Vec::with_capacity(64 + raw_pcm.len());
    out.extend_from_slice(b"fLaC");

    // STREAMINFO metadata block (last metadata block = 1, type = 0, length = 34).
    out.push(0x80);
    out.extend_from_slice(&[0x00, 0x00, 0x22]);
    let block_size = (total_frames.clamp(16, 4096)) as u16;
    out.extend_from_slice(&block_size.to_be_bytes()); // min block size
    out.extend_from_slice(&block_size.to_be_bytes()); // max block size
    out.extend_from_slice(&[0u8; 3]); // min frame size (unknown)
    out.extend_from_slice(&[0u8; 3]); // max frame size (unknown)

    // 20 bits sample_rate | 3 bits (channels - 1) | 5 bits (bps - 1) | 36 bits total_samples
    let packed_streaminfo: u64 = ((u64::from(spec.sample_rate) & 0xF_FFFF) << 44)
        | ((u64::from(spec.channels.saturating_sub(1)) & 0x7) << 41)
        | ((u64::from(bits_per_sample.saturating_sub(1)) & 0x1F) << 36)
        | ((total_frames as u64) & 0xF_FFFF_FFFF);
    out.extend_from_slice(&packed_streaminfo.to_be_bytes());
    out.extend_from_slice(&[0u8; 16]); // MD5 (optional/unset = 0)

    // Emit verbatim FLAC frames (single or chunked up to `block_size`).
    let mut frame_idx = 0usize;
    let mut flac_frame_num = 0u64;
    while frame_idx < total_frames {
        let count = (total_frames - frame_idx).min(usize::from(block_size));
        let frame_start = out.len();

        // Frame header sync code (0xFFF8 = fixed blocksize).
        out.push(0xFF);
        out.push(0xF8);

        // Block size code (0b0111 = 16-bit blocksize-1 at end of header) | sample rate code (0 = from STREAMINFO)
        out.push(0x70);
        // Channel assignment = independent (ch - 1) << 4 | sample size code (0 = from STREAMINFO) | reserved 0
        out.push(((spec.channels.saturating_sub(1)) as u8) << 4);

        // UTF-8 coded frame number (supports up to 128M frames cleanly; small test fixtures use < 128).
        write_utf8_u64(&mut out, flac_frame_num);

        // 16-bit (blocksize - 1)
        out.extend_from_slice(&((count - 1) as u16).to_be_bytes());

        // CRC-8 over frame header
        let crc8 = flac_crc8(&out[frame_start..]);
        out.push(crc8);

        // Subframes (planar per channel, byte-aligned verbatim!).
        for c in 0..ch {
            // Subframe header: 0 (pad) | 000001 (VERBATIM) | 0 (no wasted bits) = 0x02
            out.push(0x02);
            for f in 0..count {
                let sample_offset = ((frame_idx + f) * ch + c) * bytes_per_sample;
                if bytes_per_sample == 2 {
                    // Big-endian 16-bit inside FLAC subframe
                    out.push(raw_pcm[sample_offset + 1]);
                    out.push(raw_pcm[sample_offset]);
                } else {
                    // Big-endian 24-bit inside FLAC subframe
                    out.push(raw_pcm[sample_offset + 2]);
                    out.push(raw_pcm[sample_offset + 1]);
                    out.push(raw_pcm[sample_offset]);
                }
            }
        }

        // Subframes end byte-aligned since ch * count * 16/24 is already a multiple of 8 bits.
        let crc16 = flac_crc16(&out[frame_start..]);
        out.extend_from_slice(&crc16.to_be_bytes());

        frame_idx += count;
        flac_frame_num += 1;
    }

    out
}

/// Generate deterministic MSB-first 1-bit DSD byte pairs (`[frame][ch][0..2]`) for `dop_frames`.
#[must_use]
pub fn generate_reference_dsd_pairs(dop_frames: usize) -> Vec<[u8; 4]> {
    let mut pairs = Vec::with_capacity(dop_frames);
    let mut lfsr = 0x5A3Cu16;
    for f in 0..dop_frames {
        let bit = (lfsr ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
        lfsr = (lfsr >> 1) | (bit << 15);
        let l_msb = (lfsr & 0xFF) as u8;
        let l_lsb = ((lfsr >> 8) as u8) ^ ((f & 0xFF) as u8);
        let r_msb = l_msb.wrapping_add(0x3D);
        let r_lsb = l_lsb ^ 0xA5;
        pairs.push([l_msb, l_lsb, r_msb, r_lsb]);
    }
    pairs
}

/// Build the exact expected DoP v1.1 `SampleFormat::I24P` byte stream for `pairs`.
#[must_use]
pub fn expected_dop24_i24p(pairs: &[[u8; 4]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pairs.len() * 6);
    for (idx, &[l_msb, l_lsb, r_msb, r_lsb]) in pairs.iter().enumerate() {
        let marker = if (idx & 1) == 0 { 0x05 } else { 0xFA };
        out.extend_from_slice(&[l_lsb, l_msb, marker]);
        out.extend_from_slice(&[r_lsb, r_msb, marker]);
    }
    out
}

/// Encode canonical stereo LSB-first DSF bytes (exact standard Sony DSF layout).
#[must_use]
pub fn encode_dsf_stereo(dsd_rate_hz: u32, pairs: &[[u8; 4]]) -> Vec<u8> {
    let block_size_per_ch = 4096usize;
    let total_audio_bytes_per_ch = pairs.len() * 2;
    let num_blocks = total_audio_bytes_per_ch.div_ceil(block_size_per_ch).max(1);
    let data_payload_len = num_blocks * 2 * block_size_per_ch;
    let dsd_chunk_size = 28u64;
    let fmt_chunk_size = 52u64;
    let data_chunk_size = 12u64 + data_payload_len as u64;
    let total_file_size = dsd_chunk_size + fmt_chunk_size + data_chunk_size;
    let sample_count = (pairs.len() * 16) as u64;

    let mut out = Vec::with_capacity(total_file_size as usize);
    // "DSD " chunk
    out.extend_from_slice(b"DSD ");
    out.extend_from_slice(&dsd_chunk_size.to_le_bytes());
    out.extend_from_slice(&total_file_size.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());

    // "fmt " chunk
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&fmt_chunk_size.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // format_version = 1
    out.extend_from_slice(&0u32.to_le_bytes()); // format_id = DSD raw
    out.extend_from_slice(&2u32.to_le_bytes()); // stereo
    out.extend_from_slice(&2u32.to_le_bytes()); // channel_num
    out.extend_from_slice(&dsd_rate_hz.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // bits_per_sample = 1 (LSB-first)
    out.extend_from_slice(&sample_count.to_le_bytes());
    out.extend_from_slice(&(block_size_per_ch as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    // "data" chunk
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_chunk_size.to_le_bytes());

    let mut ch0_all = Vec::with_capacity(num_blocks * block_size_per_ch);
    let mut ch1_all = Vec::with_capacity(num_blocks * block_size_per_ch);
    for &[l_msb, l_lsb, r_msb, r_lsb] in pairs {
        ch0_all.push(l_msb.reverse_bits());
        ch0_all.push(l_lsb.reverse_bits());
        ch1_all.push(r_msb.reverse_bits());
        ch1_all.push(r_lsb.reverse_bits());
    }
    ch0_all.resize(num_blocks * block_size_per_ch, 0x69);
    ch1_all.resize(num_blocks * block_size_per_ch, 0x69);

    for blk in 0..num_blocks {
        let s = blk * block_size_per_ch;
        out.extend_from_slice(&ch0_all[s..s + block_size_per_ch]);
        out.extend_from_slice(&ch1_all[s..s + block_size_per_ch]);
    }
    out
}

/// Encode canonical stereo MSB-first DFF (DSDIFF) container.
#[must_use]
pub fn encode_dff_stereo(dsd_rate_hz: u32, pairs: &[[u8; 4]]) -> Vec<u8> {
    let mut prop_subchunks = Vec::new();
    // FS
    prop_subchunks.extend_from_slice(b"FS  ");
    prop_subchunks.extend_from_slice(&4u64.to_be_bytes());
    prop_subchunks.extend_from_slice(&dsd_rate_hz.to_be_bytes());
    // CHNL
    prop_subchunks.extend_from_slice(b"CHNL");
    prop_subchunks.extend_from_slice(&10u64.to_be_bytes());
    prop_subchunks.extend_from_slice(&2u16.to_be_bytes());
    prop_subchunks.extend_from_slice(b"SLFTSRGT");
    // CMPR
    prop_subchunks.extend_from_slice(b"CMPR");
    prop_subchunks.extend_from_slice(&4u64.to_be_bytes());
    prop_subchunks.extend_from_slice(b"DSD ");

    let prop_size = 4u64 + prop_subchunks.len() as u64;
    let dsd_data_len = (pairs.len() * 4) as u64;
    let frm8_size = 4u64 + 12 + prop_size + 12 + dsd_data_len;

    let mut out = Vec::with_capacity(12 + frm8_size as usize);
    out.extend_from_slice(b"FRM8");
    out.extend_from_slice(&frm8_size.to_be_bytes());
    out.extend_from_slice(b"DSD ");

    out.extend_from_slice(b"PROP");
    out.extend_from_slice(&prop_size.to_be_bytes());
    out.extend_from_slice(b"SND ");
    out.extend_from_slice(&prop_subchunks);

    out.extend_from_slice(b"DSD ");
    out.extend_from_slice(&dsd_data_len.to_be_bytes());
    for &[l_msb, l_lsb, r_msb, r_lsb] in pairs {
        out.extend_from_slice(&[l_msb, r_msb, l_lsb, r_lsb]);
    }
    out
}

fn write_utf8_u64(out: &mut Vec<u8>, v: u64) {
    if v < 0x80 {
        out.push(v as u8);
    } else if v < 0x800 {
        out.push(0xC0 | ((v >> 6) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else {
        out.push(0xE0 | ((v >> 12) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    }
}

fn flac_crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn flac_crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}
