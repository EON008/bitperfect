//! Zero-float integer planar-to-interleaved sample packing and SMPTE channel mapping.

use std::ops::Range;

use symphonia::core::audio::{Audio, Channels, GenericAudioBufferRef, Position};

use crate::core::{EngineError, SampleFormat, default_channel_mask};

/// Windows `WAVEFORMATEXTENSIBLE` speaker bit order (bits 0..17 in SMPTE order).
const WINDOWS_SMPTE_POSITIONS: [Position; 18] = [
    Position::FRONT_LEFT,
    Position::FRONT_RIGHT,
    Position::FRONT_CENTER,
    Position::LFE1,
    Position::REAR_LEFT,
    Position::REAR_RIGHT,
    Position::FRONT_LEFT_CENTER,
    Position::FRONT_RIGHT_CENTER,
    Position::REAR_CENTER,
    Position::SIDE_LEFT,
    Position::SIDE_RIGHT,
    Position::TOP_CENTER,
    Position::TOP_FRONT_LEFT,
    Position::TOP_FRONT_CENTER,
    Position::TOP_FRONT_RIGHT,
    Position::TOP_REAR_LEFT,
    Position::TOP_REAR_CENTER,
    Position::TOP_REAR_RIGHT,
];

/// Compute Windows `dwChannelMask` and Symphonia plane-to-SMPTE channel permutation table.
#[must_use]
pub fn compute_channel_layout(
    channels: Option<&Channels>,
    fallback_count: u16,
) -> (u32, Vec<usize>) {
    let Some(ch) = channels else {
        let count = fallback_count.max(1);
        return (default_channel_mask(count), (0..count as usize).collect());
    };

    match ch {
        Channels::Positioned(pos) => {
            let mask = (pos.bits() & 0x3_FFFF) as u32;
            let mut order = Vec::with_capacity(pos.bits().count_ones() as usize);
            for speaker in WINDOWS_SMPTE_POSITIONS {
                if pos.contains(speaker) {
                    if let Some(idx) = ch.get_canonical_index_for_positioned_channel(speaker) {
                        order.push(idx);
                    }
                }
            }
            if order.is_empty() {
                let count = fallback_count.max(1);
                (default_channel_mask(count), (0..count as usize).collect())
            } else {
                (mask, order)
            }
        }
        Channels::Custom(labels) => {
            use symphonia::core::audio::ChannelLabel;
            let mut positioned: Vec<(u32, usize)> = Vec::new();
            let mut fallback = Vec::with_capacity(labels.len());
            let mut mask = 0u32;

            for (idx, label) in labels.iter().enumerate() {
                fallback.push(idx);
                if let ChannelLabel::Positioned(pos) = label {
                    let bits = (pos.bits() & 0x3_FFFF) as u32;
                    if bits.count_ones() == 1 {
                        mask |= bits;
                        positioned.push((bits, idx));
                    }
                }
            }

            if positioned.len() == labels.len() && !positioned.is_empty() {
                positioned.sort_by_key(|(bit, _)| *bit);
                let order = positioned.into_iter().map(|(_, idx)| idx).collect();
                (mask, order)
            } else {
                let count = labels.len() as u16;
                (default_channel_mask(count), fallback)
            }
        }
        _ => {
            let count = u16::try_from(ch.count()).unwrap_or(fallback_count).max(1);
            (default_channel_mask(count), (0..count as usize).collect())
        }
    }
}

/// Output of packing a decoded frame slice into an `AudioBlock` data buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackStats {
    pub frames_written: usize,
    pub bytes_written: usize,
    /// IEEE-754 bit pattern of UI read-only left peak (`0.0..=1.0`).
    pub peak_l_bits: u32,
    /// IEEE-754 bit pattern of UI read-only right peak (`0.0..=1.0`).
    pub peak_r_bits: u32,
}

/// Pack a slice `[frame_range]` of Symphonia's planar `GenericAudioBufferRef` directly into
/// interleaved little-endian bytes in `out_bytes` without any float round-trips for integer PCM.
///
/// `source_bits_per_sample` indicates the true significant precision of the decoded source stream
/// (for example `16` or `24` inside `FlacDecoder`/`AlacDecoder`'s MSB-aligned `S32` output).
pub fn pack_audio_buffer(
    buf: &GenericAudioBufferRef<'_>,
    frame_range: Range<usize>,
    source_bits_per_sample: u16,
    target_format: SampleFormat,
    channel_order: &[usize],
    allow_lossy_float_to_int: bool,
    out_bytes: &mut [u8],
) -> Result<PackStats, EngineError> {
    let frames = frame_range.len();
    let channels = channel_order.len();
    if channels == 0 || frames == 0 {
        return Ok(PackStats {
            frames_written: 0,
            bytes_written: 0,
            peak_l_bits: 0,
            peak_r_bits: 0,
        });
    }

    let bytes_per_sample = target_format.bytes_per_sample();
    let needed_bytes = frames * channels * bytes_per_sample;
    if out_bytes.len() < needed_bytes {
        return Err(EngineError::InvalidState {
            message: format!(
                "AudioBlock buffer too small: need {needed_bytes} bytes, have {}",
                out_bytes.len()
            ),
        });
    }

    let mut max_l: f32 = 0.0;
    let mut max_r: f32 = 0.0;

    let mut update_peak_i32 = |ch_idx: usize, val: i32| {
        let norm = (val as i64).unsigned_abs() as f32 / (i32::MAX as f32 + 1.0);
        if ch_idx == 0 {
            if norm > max_l {
                max_l = norm;
            }
            if channels == 1 && norm > max_r {
                max_r = norm;
            }
        } else if ch_idx == 1 && norm > max_r {
            max_r = norm;
        }
    };

    match buf {
        GenericAudioBufferRef::S16(b) => {
            pack_planes(
                *b,
                frame_range,
                channel_order,
                bytes_per_sample,
                out_bytes,
                |ch_idx, s, dst| {
                    let s32 = i32::from(s) << 16;
                    update_peak_i32(ch_idx, s32);
                    write_from_i32_msb(s32, target_format, 16, dst)
                },
            )?;
        }
        GenericAudioBufferRef::S24(b) => {
            pack_planes(
                *b,
                frame_range,
                channel_order,
                bytes_per_sample,
                out_bytes,
                |ch_idx, s, dst| {
                    // Symphonia `i24::inner()` is sign-extended in the lower 24 bits; shift << 8 for MSB alignment.
                    let s32 = s.inner() << 8;
                    debug_assert_eq!(s32 & 0xFF, 0, "S24 shifted into I32 must have 0x00 LSB");
                    update_peak_i32(ch_idx, s32);
                    write_from_i32_msb(s32, target_format, 24, dst)
                },
            )?;
        }
        GenericAudioBufferRef::S32(b) => {
            // Note: `FlacDecoder` & `AlacDecoder` always output `S32` already left-shifted by
            // `(32 - bits_per_sample)`. `source_bits_per_sample` enforces INV-1 (no silent truncation).
            pack_planes(
                *b,
                frame_range,
                channel_order,
                bytes_per_sample,
                out_bytes,
                |ch_idx, s, dst| {
                    update_peak_i32(ch_idx, s);
                    write_from_i32_msb(s, target_format, source_bits_per_sample, dst)
                },
            )?;
        }
        GenericAudioBufferRef::U8(b) => {
            pack_planes(
                *b,
                frame_range,
                channel_order,
                bytes_per_sample,
                out_bytes,
                |ch_idx, s, dst| {
                    let s16 = (i16::from(s) - 128) << 8;
                    let s32 = i32::from(s16) << 16;
                    update_peak_i32(ch_idx, s32);
                    write_from_i32_msb(s32, target_format, 8, dst)
                },
            )?;
        }
        GenericAudioBufferRef::S8(b) => {
            pack_planes(
                *b,
                frame_range,
                channel_order,
                bytes_per_sample,
                out_bytes,
                |ch_idx, s, dst| {
                    let s32 = i32::from(s) << 24;
                    update_peak_i32(ch_idx, s32);
                    write_from_i32_msb(s32, target_format, 8, dst)
                },
            )?;
        }
        GenericAudioBufferRef::U16(b) => {
            pack_planes(
                *b,
                frame_range,
                channel_order,
                bytes_per_sample,
                out_bytes,
                |ch_idx, s, dst| {
                    let signed = (s ^ 0x8000) as i16;
                    let s32 = i32::from(signed) << 16;
                    update_peak_i32(ch_idx, s32);
                    write_from_i32_msb(s32, target_format, 16, dst)
                },
            )?;
        }
        GenericAudioBufferRef::U24(b) => {
            pack_planes(
                *b,
                frame_range,
                channel_order,
                bytes_per_sample,
                out_bytes,
                |ch_idx, s, dst| {
                    let signed = ((s.inner() ^ 0x0080_0000) << 8) as i32;
                    update_peak_i32(ch_idx, signed);
                    write_from_i32_msb(signed, target_format, 24, dst)
                },
            )?;
        }
        GenericAudioBufferRef::U32(b) => {
            pack_planes(
                *b,
                frame_range,
                channel_order,
                bytes_per_sample,
                out_bytes,
                |ch_idx, s, dst| {
                    let signed = (s ^ 0x8000_0000) as i32;
                    update_peak_i32(ch_idx, signed);
                    write_from_i32_msb(signed, target_format, 32, dst)
                },
            )?;
        }
        GenericAudioBufferRef::F32(b) => {
            pack_planes(
                *b,
                frame_range,
                channel_order,
                bytes_per_sample,
                out_bytes,
                |ch_idx, s, dst| {
                    let norm = s.abs().clamp(0.0, 1.0);
                    if ch_idx == 0 {
                        if norm > max_l {
                            max_l = norm;
                        }
                        if channels == 1 && norm > max_r {
                            max_r = norm;
                        }
                    } else if ch_idx == 1 && norm > max_r {
                        max_r = norm;
                    }
                    write_from_f32(s, target_format, allow_lossy_float_to_int, dst)
                },
            )?;
        }
        GenericAudioBufferRef::F64(b) => {
            pack_planes(
                *b,
                frame_range,
                channel_order,
                bytes_per_sample,
                out_bytes,
                |ch_idx, s, dst| {
                    let f = s as f32;
                    let norm = f.abs().clamp(0.0, 1.0);
                    if ch_idx == 0 {
                        if norm > max_l {
                            max_l = norm;
                        }
                        if channels == 1 && norm > max_r {
                            max_r = norm;
                        }
                    } else if ch_idx == 1 && norm > max_r {
                        max_r = norm;
                    }
                    write_from_f32(f, target_format, allow_lossy_float_to_int, dst)
                },
            )?;
        }
    }

    Ok(PackStats {
        frames_written: frames,
        bytes_written: needed_bytes,
        peak_l_bits: max_l.clamp(0.0, 1.0).to_bits(),
        peak_r_bits: max_r.clamp(0.0, 1.0).to_bits(),
    })
}

fn pack_planes<S, B, F>(
    buf: &B,
    frame_range: Range<usize>,
    channel_order: &[usize],
    bytes_per_sample: usize,
    out_bytes: &mut [u8],
    mut emit_sample: F,
) -> Result<(), EngineError>
where
    S: symphonia::core::audio::sample::Sample,
    B: Audio<S>,
    F: FnMut(usize, S, &mut [u8]) -> Result<(), EngineError>,
{
    let num_planes = buf.num_planes();
    for &plane_idx in channel_order {
        if plane_idx >= num_planes {
            return Err(EngineError::Decode {
                path: None,
                message: format!(
                    "Channel plane {plane_idx} out of bounds (buffer has {num_planes} planes)"
                ),
            });
        }
    }

    let frames = frame_range.len();
    let channels = channel_order.len();
    let frame_stride = channels * bytes_per_sample;

    for (out_frame_idx, src_frame_idx) in frame_range.enumerate() {
        let frame_offset = out_frame_idx * frame_stride;
        for (out_ch, &plane_idx) in channel_order.iter().enumerate() {
            let plane = buf.plane(plane_idx).ok_or_else(|| EngineError::Decode {
                path: None,
                message: format!("Missing audio plane {plane_idx}"),
            })?;
            let sample = *plane
                .get(src_frame_idx)
                .ok_or_else(|| EngineError::Decode {
                    path: None,
                    message: format!("Audio frame index {src_frame_idx} out of range"),
                })?;
            let start = frame_offset + out_ch * bytes_per_sample;
            emit_sample(
                out_ch,
                sample,
                &mut out_bytes[start..start + bytes_per_sample],
            )?;
        }
    }

    let _ = frames;
    Ok(())
}

/// Write an MSB-aligned 32-bit signed integer sample into the target `SampleFormat` lane.
#[inline]
fn write_from_i32_msb(
    s32_msb: i32,
    target_format: SampleFormat,
    source_bits: u16,
    dst: &mut [u8],
) -> Result<(), EngineError> {
    match target_format {
        SampleFormat::I16 => {
            if source_bits > 16 {
                return Err(EngineError::InvalidState {
                    message: format!(
                        "INV-1 violation: refused silent truncation from {source_bits}-bit to I16"
                    ),
                });
            }
            let s16 = (s32_msb >> 16) as i16;
            dst.copy_from_slice(&s16.to_le_bytes());
        }
        SampleFormat::I24P => {
            if source_bits > 24 {
                return Err(EngineError::InvalidState {
                    message: format!(
                        "INV-1 violation: refused silent truncation from {source_bits}-bit to I24P"
                    ),
                });
            }
            debug_assert_eq!(
                s32_msb & 0xFF,
                0,
                "LSB byte must be 0x00 for <=24-bit MSB i32"
            );
            let le = s32_msb.to_le_bytes();
            dst[0] = le[1];
            dst[1] = le[2];
            dst[2] = le[3];
        }
        SampleFormat::I24In32 => {
            if source_bits > 24 {
                return Err(EngineError::InvalidState {
                    message: format!(
                        "INV-1 violation: refused silent truncation from {source_bits}-bit to I24In32"
                    ),
                });
            }
            debug_assert_eq!(
                s32_msb & 0xFF,
                0,
                "INV-3 violation: I24In32 LSB byte [7..0] must be 0x00"
            );
            dst.copy_from_slice(&s32_msb.to_le_bytes());
        }
        SampleFormat::I32 => {
            dst.copy_from_slice(&s32_msb.to_le_bytes());
        }
        SampleFormat::F32 | SampleFormat::DoP24 | SampleFormat::DsdRaw => {
            return Err(EngineError::InvalidState {
                message: format!("INV-2 violation: cannot pack integer PCM into {target_format:?}"),
            });
        }
    }
    Ok(())
}

/// Write an IEEE float sample into `F32` (bit-perfect) or explicit lossy fallback integer format.
#[inline]
fn write_from_f32(
    sample: f32,
    target_format: SampleFormat,
    allow_lossy_float_to_int: bool,
    dst: &mut [u8],
) -> Result<(), EngineError> {
    match target_format {
        SampleFormat::F32 => {
            dst.copy_from_slice(&sample.to_le_bytes());
            Ok(())
        }
        SampleFormat::I32 | SampleFormat::I24In32 | SampleFormat::I24P | SampleFormat::I16 => {
            if !allow_lossy_float_to_int {
                return Err(EngineError::InvalidState {
                    message: format!(
                        "INV-1 violation: refused implicit float-to-{target_format:?} conversion"
                    ),
                });
            }
            let clamped = sample.clamp(-1.0, 1.0);
            let scaled = if clamped <= -1.0 {
                i32::MIN
            } else if clamped >= 1.0 {
                i32::MAX
            } else {
                (clamped as f64 * (i32::MAX as f64)).round() as i32
            };
            match target_format {
                SampleFormat::I16 => {
                    let s16 = (scaled >> 16) as i16;
                    dst.copy_from_slice(&s16.to_le_bytes());
                }
                SampleFormat::I24P => {
                    let le = (scaled & !0xFF).to_le_bytes();
                    dst.copy_from_slice(&le[1..4]);
                }
                SampleFormat::I24In32 => {
                    let masked = scaled & !0xFF;
                    dst.copy_from_slice(&masked.to_le_bytes());
                }
                SampleFormat::I32 => {
                    dst.copy_from_slice(&scaled.to_le_bytes());
                }
                SampleFormat::F32 | SampleFormat::DoP24 | SampleFormat::DsdRaw => {
                    return Err(EngineError::InvalidState {
                        message: "Unexpected target format in float-to-int converter".to_owned(),
                    });
                }
            }
            Ok(())
        }
        SampleFormat::DoP24 | SampleFormat::DsdRaw => Err(EngineError::InvalidState {
            message: "Cannot write float PCM into DSD lane".to_owned(),
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use symphonia::core::audio::{
        AudioBuffer, AudioMut, AudioSpec, GenericAudioBufferRef, Position, layouts, sample::i24,
    };

    use super::*;

    #[test]
    fn s24_to_i24in32_shifts_msb_and_zeroes_lsb() {
        let spec = AudioSpec::new(96_000, layouts::CHANNEL_LAYOUT_STEREO);
        let mut ab = AudioBuffer::<i24>::new(spec, 2);
        ab.render_uninit(Some(2));
        ab.plane_mut(0)
            .expect("L")
            .copy_from_slice(&[i24::MIN, i24::from(0x0012_3456)]);
        ab.plane_mut(1)
            .expect("R")
            .copy_from_slice(&[i24::MAX, i24::from(-1)]);

        let gref = GenericAudioBufferRef::S24(&ab);
        let mut out = [0u8; 16];
        let stats = pack_audio_buffer(
            &gref,
            0..2,
            24,
            SampleFormat::I24In32,
            &[0, 1],
            false,
            &mut out,
        )
        .expect("pack s24");

        assert_eq!(stats.frames_written, 2);
        assert_eq!(stats.bytes_written, 16);

        let words: Vec<i32> = out
            .chunks_exact(4)
            .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        for &w in &words {
            assert_eq!(w & 0xFF, 0, "LSB byte must be 0x00");
        }
        assert_eq!(words[0] >> 8, -8_388_608);
        assert_eq!(words[1] >> 8, 8_388_607);
        assert_eq!(words[2] >> 8, 0x0012_3456);
        assert_eq!(words[3] >> 8, -1);
    }

    #[test]
    fn s32_flac_16bit_unpacks_bit_perfect_to_i16() {
        let spec = AudioSpec::new(44_100, layouts::CHANNEL_LAYOUT_STEREO);
        let mut ab = AudioBuffer::<i32>::new(spec, 2);
        ab.render_uninit(Some(2));
        ab.plane_mut(0)
            .expect("L")
            .copy_from_slice(&[(i16::MIN as i32) << 16, 12345 << 16]);
        ab.plane_mut(1)
            .expect("R")
            .copy_from_slice(&[(i16::MAX as i32) << 16, (-5432i32) << 16]);

        let gref = GenericAudioBufferRef::S32(&ab);
        let mut out = [0u8; 8];
        pack_audio_buffer(&gref, 0..2, 16, SampleFormat::I16, &[0, 1], false, &mut out)
            .expect("pack 16-bit flac");

        let samples: Vec<i16> = out
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(samples, vec![i16::MIN, i16::MAX, 12345, -5432]);
    }

    #[test]
    fn refuses_silent_truncation_from_32bit_to_24bit() {
        let spec = AudioSpec::new(48_000, layouts::CHANNEL_LAYOUT_STEREO);
        let mut ab = AudioBuffer::<i32>::new(spec, 1);
        ab.render_uninit(Some(1));
        ab.plane_mut(0).expect("L")[0] = 0x1234_5678;
        ab.plane_mut(1).expect("R")[0] = 0x1234_5678;

        let gref = GenericAudioBufferRef::S32(&ab);
        let mut out = [0u8; 8];
        let err = pack_audio_buffer(
            &gref,
            0..1,
            32,
            SampleFormat::I24In32,
            &[0, 1],
            false,
            &mut out,
        )
        .expect_err("must reject 32->24 truncation");
        assert!(matches!(err, EngineError::InvalidState { .. }));
    }

    #[test]
    fn custom_channel_labels_permute_to_smpte_order() {
        use symphonia::core::audio::ChannelLabel;
        // File stores [FC, FL, FR] -> Windows SMPTE order must be [FL, FR, FC] (indices [1, 2, 0]).
        let channels = Channels::from(vec![
            ChannelLabel::Positioned(Position::FRONT_CENTER),
            ChannelLabel::Positioned(Position::FRONT_LEFT),
            ChannelLabel::Positioned(Position::FRONT_RIGHT),
        ]);
        let (mask, order) = compute_channel_layout(Some(&channels), 3);
        assert_eq!(mask, 0x0000_0007);
        assert_eq!(order, vec![1, 2, 0]);
    }
}
