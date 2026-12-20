//! Steinberg ASIO sample type mapping and zero-allocation planar channel deinterleaving.

use bp_engine::SampleFormat;

/// Canonical Steinberg ASIO `ASIOSampleType` identifiers (`asio.h` / `kASIODSDFormat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum AsioSampleType {
    Int16MSB = 0,
    Int24MSB = 1,
    Int32MSB = 2,
    Float32MSB = 3,
    Float64MSB = 4,
    Int32MSB16 = 8,
    Int32MSB18 = 9,
    Int32MSB20 = 10,
    Int32MSB24 = 11,
    Int16LSB = 16,
    Int24LSB = 17,
    Int32LSB = 18,
    Float32LSB = 19,
    Float64LSB = 20,
    Int32LSB16 = 24,
    Int32LSB18 = 25,
    Int32LSB20 = 26,
    Int32LSB24 = 27,
    DsdInt8LSB1 = 32,
    DsdInt8MSB1 = 33,
    DsdInt8MSB8 = 34,
}

impl AsioSampleType {
    /// Convert raw C `ASIOSampleType` integer returned by `IASIO::getChannelInfo`.
    #[must_use]
    pub const fn from_raw(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::Int16MSB),
            1 => Some(Self::Int24MSB),
            2 => Some(Self::Int32MSB),
            3 => Some(Self::Float32MSB),
            4 => Some(Self::Float64MSB),
            8 => Some(Self::Int32MSB16),
            9 => Some(Self::Int32MSB18),
            10 => Some(Self::Int32MSB20),
            11 => Some(Self::Int32MSB24),
            16 => Some(Self::Int16LSB),
            17 => Some(Self::Int24LSB),
            18 => Some(Self::Int32LSB),
            19 => Some(Self::Float32LSB),
            20 => Some(Self::Float64LSB),
            24 => Some(Self::Int32LSB16),
            25 => Some(Self::Int32LSB18),
            26 => Some(Self::Int32LSB20),
            27 => Some(Self::Int32LSB24),
            32 => Some(Self::DsdInt8LSB1),
            33 => Some(Self::DsdInt8MSB1),
            34 => Some(Self::DsdInt8MSB8),
            _ => None,
        }
    }

    /// Steinberg `ASIOIoFormatType`: `kASIOPCMFormat = 0`, `kASIODSDFormat = 1`.
    #[must_use]
    pub const fn io_format_type(self) -> i32 {
        match self {
            Self::DsdInt8LSB1 | Self::DsdInt8MSB1 | Self::DsdInt8MSB8 => 1,
            _ => 0,
        }
    }

    /// Bytes per mono sample inside a single planar ASIO buffer slot.
    #[must_use]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::DsdInt8LSB1 | Self::DsdInt8MSB1 | Self::DsdInt8MSB8 => 1,
            Self::Int16MSB | Self::Int16LSB => 2,
            Self::Int24MSB | Self::Int24LSB => 3,
            Self::Int32MSB
            | Self::Float32MSB
            | Self::Int32MSB16
            | Self::Int32MSB18
            | Self::Int32MSB20
            | Self::Int32MSB24
            | Self::Int32LSB
            | Self::Float32LSB
            | Self::Int32LSB16
            | Self::Int32LSB18
            | Self::Int32LSB20
            | Self::Int32LSB24 => 4,
            Self::Float64MSB | Self::Float64LSB => 8,
        }
    }

    /// Map a Steinberg `ASIOSampleType` to its primary equivalent `bp-engine` [`SampleFormat`].
    /// Note that `Int32LSB` is MSB-aligned in ASIO (`I32` / zero-padded `I24In32`), while
    /// `Int32LSB24` is right-aligned `[23..0]` sign-extended in hardware DMA registers.
    #[must_use]
    pub const fn to_engine_format(self) -> Option<SampleFormat> {
        match self {
            Self::Int16LSB | Self::Int16MSB => Some(SampleFormat::I16),
            Self::Int24LSB | Self::Int24MSB => Some(SampleFormat::I24P),
            Self::Int32LSB24
            | Self::Int32MSB24
            | Self::Int32LSB20
            | Self::Int32MSB20
            | Self::Int32LSB18
            | Self::Int32MSB18 => Some(SampleFormat::I24In32),
            Self::Int32LSB16 | Self::Int32MSB16 => Some(SampleFormat::I16),
            Self::Int32LSB | Self::Int32MSB => Some(SampleFormat::I32),
            Self::Float32LSB | Self::Float32MSB => Some(SampleFormat::F32),
            Self::DsdInt8MSB8 | Self::DsdInt8MSB1 | Self::DsdInt8LSB1 => Some(SampleFormat::DsdRaw),
            Self::Float64LSB | Self::Float64MSB => None,
        }
    }

    /// All engine sample formats natively supported by this ASIO hardware channel type without
    /// lossy bit-depth truncation or int<->float conversion.
    #[must_use]
    pub const fn supports_lossless_source(self, fmt: SampleFormat) -> bool {
        matches!(
            (self, fmt),
            (
                Self::Int32LSB | Self::Int32MSB,
                SampleFormat::I16
                    | SampleFormat::I24P
                    | SampleFormat::I24In32
                    | SampleFormat::I32
                    | SampleFormat::DoP24
            ) | (
                Self::Int32LSB24 | Self::Int32MSB24,
                SampleFormat::I16
                    | SampleFormat::I24P
                    | SampleFormat::I24In32
                    | SampleFormat::DoP24
            ) | (Self::Int32LSB16 | Self::Int32MSB16, SampleFormat::I16)
                | (
                    Self::Int24LSB | Self::Int24MSB,
                    SampleFormat::I16
                        | SampleFormat::I24P
                        | SampleFormat::I24In32
                        | SampleFormat::DoP24
                )
                | (Self::Int16LSB | Self::Int16MSB, SampleFormat::I16)
                | (Self::Float32LSB | Self::Float32MSB, SampleFormat::F32)
                | (
                    Self::DsdInt8MSB8 | Self::DsdInt8MSB1 | Self::DsdInt8LSB1,
                    SampleFormat::DsdRaw
                )
        )
    }

    /// Primary preferred container `SampleFormat` fed into `DecodeThread` for a given source format
    /// and hardware `AsioSampleType` (never silently truncates integer width unless `allow_lossy`
    /// is explicitly set by non-bit-perfect fallback policy).
    #[must_use]
    pub const fn preferred_block_format(
        self,
        requested: SampleFormat,
        allow_lossy: bool,
    ) -> Option<SampleFormat> {
        if matches!(
            self,
            Self::DsdInt8MSB8 | Self::DsdInt8MSB1 | Self::DsdInt8LSB1
        ) {
            return if requested.is_dsd() {
                Some(SampleFormat::DsdRaw)
            } else {
                None
            };
        }

        if matches!(requested, SampleFormat::DoP24) {
            return match self {
                Self::Int32LSB | Self::Int32MSB => Some(SampleFormat::I24In32),
                Self::Int24LSB | Self::Int24MSB | Self::Int32LSB24 | Self::Int32MSB24 => {
                    Some(SampleFormat::I24P)
                }
                _ => None,
            };
        }

        match self {
            Self::Int32LSB | Self::Int32MSB => match requested {
                SampleFormat::I16 => Some(SampleFormat::I16),
                SampleFormat::I24P => Some(SampleFormat::I24P),
                SampleFormat::I24In32 => Some(SampleFormat::I24In32),
                SampleFormat::I32 => Some(SampleFormat::I32),
                SampleFormat::F32 if allow_lossy => Some(SampleFormat::F32),
                _ => None,
            },
            Self::Int32LSB24 | Self::Int32MSB24 => match requested {
                SampleFormat::I16 => Some(SampleFormat::I16),
                SampleFormat::I24P | SampleFormat::I24In32 => Some(requested),
                SampleFormat::F32 if allow_lossy => Some(SampleFormat::F32),
                SampleFormat::I32 if allow_lossy => Some(SampleFormat::I32),
                _ => None,
            },
            Self::Int32LSB16 | Self::Int32MSB16 | Self::Int16LSB | Self::Int16MSB => {
                match requested {
                    SampleFormat::I16 => Some(SampleFormat::I16),
                    SampleFormat::F32
                    | SampleFormat::I24P
                    | SampleFormat::I24In32
                    | SampleFormat::I32
                        if allow_lossy =>
                    {
                        Some(requested)
                    }
                    _ => None,
                }
            }
            Self::Int24LSB | Self::Int24MSB => match requested {
                SampleFormat::I16 | SampleFormat::I24P | SampleFormat::I24In32 => Some(requested),
                SampleFormat::F32 | SampleFormat::I32 if allow_lossy => Some(requested),
                _ => None,
            },
            Self::Float32LSB | Self::Float32MSB => match requested {
                SampleFormat::F32 => Some(SampleFormat::F32),
                SampleFormat::I16
                | SampleFormat::I24P
                | SampleFormat::I24In32
                | SampleFormat::I32
                    if allow_lossy =>
                {
                    Some(requested)
                }
                _ => None,
            },
            Self::Float64LSB | Self::Float64MSB => {
                if allow_lossy && !requested.is_dsd() {
                    Some(requested)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Map a `bp-engine` [`SampleFormat`] to preferred Steinberg ASIO sample type.
    #[must_use]
    pub const fn from_engine_format(fmt: SampleFormat) -> Option<Self> {
        match fmt {
            SampleFormat::I16 => Some(Self::Int16LSB),
            SampleFormat::I24P | SampleFormat::DoP24 => Some(Self::Int24LSB),
            SampleFormat::I24In32 => Some(Self::Int32LSB),
            SampleFormat::I32 => Some(Self::Int32LSB),
            SampleFormat::F32 => Some(Self::Float32LSB),
            SampleFormat::DsdRaw => Some(Self::DsdInt8MSB8),
        }
    }
}

/// Value used to fill idle/paused ASIO planar buffers cleanly without pops.
#[must_use]
pub const fn silence_byte_for_asio(sample_type: AsioSampleType) -> u8 {
    match sample_type {
        AsioSampleType::DsdInt8LSB1 | AsioSampleType::DsdInt8MSB1 | AsioSampleType::DsdInt8MSB8 => {
            0x69
        }
        _ => 0x00,
    }
}

/// Zero-allocation deinterleave directly into raw ASIO driver buffer pointers (`bufferSwitch`).
///
/// # Safety
/// Every `dst_ptrs[ch]` for `ch in 0..channels` MUST point to writable planar memory of at least
/// `frames * src_or_dst_plane_stride` bytes (where DSD = `frames * 2` bytes, PCM = `frames * dst_type.bytes_per_sample()`).
pub unsafe fn deinterleave_block_to_asio_raw_ptrs(
    interleaved_src: &[u8],
    src_format: SampleFormat,
    dst_type: AsioSampleType,
    channels: usize,
    frames: usize,
    dst_ptrs: &[*mut core::ffi::c_void],
) -> Result<(), &'static str> {
    if channels == 0 || dst_ptrs.len() < channels {
        return Err("Insufficient ASIO planar destination channels");
    }
    let plane_bytes = if src_format == SampleFormat::DsdRaw {
        frames * 2
    } else {
        frames * dst_type.bytes_per_sample()
    };

    const MAX_STACK_CH: usize = 32;
    if channels > MAX_STACK_CH {
        return Err("Channel count exceeds stack limit (32)");
    }

    let mut stack_slices: [&mut [u8]; MAX_STACK_CH] = [
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
        &mut [],
    ];
    for ch in 0..channels {
        let p = dst_ptrs[ch];
        if p.is_null() {
            return Err("Null ASIO driver buffer pointer");
        }
        // SAFETY: Caller guarantees `p` is valid writable ASIO DMA plane for `plane_bytes`.
        stack_slices[ch] = unsafe { std::slice::from_raw_parts_mut(p.cast::<u8>(), plane_bytes) };
    }

    deinterleave_block_to_asio_planes(
        interleaved_src,
        src_format,
        dst_type,
        channels,
        frames,
        &mut stack_slices[..channels],
    )
}

/// Zero-allocation deinterleaving copy from an interleaved `AudioBlock` payload directly into
/// Steinberg ASIO per-channel planar driver buffers.
///
/// For native `DsdRaw` streams (`kASIODSDFormat`), each engine frame carries 2 MSB-first bytes per
/// channel (`16 DSD bits`); `DsdInt8MSB8` preserves byte order while `DsdInt8LSB1` reverses bits.
pub fn deinterleave_block_to_asio_planes(
    interleaved_src: &[u8],
    src_format: SampleFormat,
    dst_type: AsioSampleType,
    channels: usize,
    frames: usize,
    planes: &mut [&mut [u8]],
) -> Result<(), &'static str> {
    if planes.len() < channels || channels == 0 {
        return Err("Insufficient ASIO planar destination channels");
    }

    if src_format == SampleFormat::DsdRaw {
        let src_bytes_per_ch = 2usize; // 16 DSD bits/frame
        let needed_src = frames * channels * src_bytes_per_ch;
        let needed_dst = frames * src_bytes_per_ch;
        if interleaved_src.len() < needed_src {
            return Err("Source DSD buffer shorter than frame count");
        }
        for plane in planes.iter().take(channels) {
            if plane.len() < needed_dst {
                return Err("ASIO DSD planar buffer smaller than frame count");
            }
        }
        let reverse_bits = matches!(dst_type, AsioSampleType::DsdInt8LSB1);
        for f in 0..frames {
            for (ch, plane) in planes.iter_mut().enumerate().take(channels) {
                let s_off = (f * channels + ch) * 2;
                let d_off = f * 2;
                let b0 = interleaved_src[s_off];
                let b1 = interleaved_src[s_off + 1];
                plane[d_off] = if reverse_bits { b0.reverse_bits() } else { b0 };
                plane[d_off + 1] = if reverse_bits { b1.reverse_bits() } else { b1 };
            }
        }
        return Ok(());
    }

    let src_bps = src_format.bytes_per_sample();
    let dst_bps = dst_type.bytes_per_sample();
    if interleaved_src.len() < frames * channels * src_bps {
        return Err("Source PCM buffer shorter than frame count");
    }
    for plane in planes.iter().take(channels) {
        if plane.len() < frames * dst_bps {
            return Err("ASIO PCM planar buffer shorter than frame count");
        }
    }

    // Fast exact little-endian match.
    if matches!(
        (src_format, dst_type),
        (SampleFormat::I16, AsioSampleType::Int16LSB)
            | (
                SampleFormat::I24P | SampleFormat::DoP24,
                AsioSampleType::Int24LSB
            )
            | (
                SampleFormat::I24In32 | SampleFormat::I32,
                AsioSampleType::Int32LSB
            )
            | (SampleFormat::F32, AsioSampleType::Float32LSB)
    ) {
        for f in 0..frames {
            for (ch, plane) in planes.iter_mut().enumerate().take(channels) {
                let s_off = (f * channels + ch) * src_bps;
                let d_off = f * dst_bps;
                plane[d_off..d_off + dst_bps]
                    .copy_from_slice(&interleaved_src[s_off..s_off + dst_bps]);
            }
        }
        return Ok(());
    }

    for f in 0..frames {
        for (ch, plane) in planes.iter_mut().enumerate().take(channels) {
            let s_off = (f * channels + ch) * src_bps;
            let src_slice = &interleaved_src[s_off..s_off + src_bps];
            let d_off = f * dst_bps;
            let dst_slice = &mut plane[d_off..d_off + dst_bps];
            pack_sample_to_asio(src_slice, src_format, dst_type, dst_slice);
        }
    }

    Ok(())
}

#[inline]
fn read_src_msb_i32_or_f32(src: &[u8], fmt: SampleFormat) -> (i32, f32) {
    match fmt {
        SampleFormat::I16 => {
            let s = i16::from_le_bytes([src[0], src[1]]);
            (i32::from(s) << 16, f32::from(s) / 32_768.0)
        }
        SampleFormat::I24P | SampleFormat::DoP24 => {
            let s32 = ((i32::from(src[2] as i8)) << 24)
                | (i32::from(src[1]) << 16)
                | (i32::from(src[0]) << 8);
            (s32, (s32 >> 8) as f32 / 8_388_608.0)
        }
        SampleFormat::I24In32 => {
            let s32 = i32::from_le_bytes([src[0], src[1], src[2], src[3]]);
            (s32, (s32 >> 8) as f32 / 8_388_608.0)
        }
        SampleFormat::I32 => {
            let s32 = i32::from_le_bytes([src[0], src[1], src[2], src[3]]);
            (s32, (s32 as f64 / 2_147_483_648.0) as f32)
        }
        SampleFormat::F32 => {
            let f = f32::from_le_bytes([src[0], src[1], src[2], src[3]]).clamp(-1.0, 1.0);
            let scaled = (f64::from(f) * 2_147_483_647.0).round();
            let s32 = scaled.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            (s32, f)
        }
        SampleFormat::DsdRaw => (0, 0.0),
    }
}

#[inline]
fn pack_sample_to_asio(
    src: &[u8],
    src_format: SampleFormat,
    dst_type: AsioSampleType,
    dst: &mut [u8],
) {
    let (s32_msb, f32_val) = read_src_msb_i32_or_f32(src, src_format);
    match dst_type {
        AsioSampleType::Int16LSB => {
            let s16 = (s32_msb >> 16) as i16;
            dst.copy_from_slice(&s16.to_le_bytes());
        }
        AsioSampleType::Int16MSB => {
            let s16 = (s32_msb >> 16) as i16;
            dst.copy_from_slice(&s16.to_be_bytes());
        }
        AsioSampleType::Int24LSB => {
            let le = s32_msb.to_le_bytes();
            dst.copy_from_slice(&le[1..4]);
        }
        AsioSampleType::Int24MSB => {
            let be = s32_msb.to_be_bytes();
            dst.copy_from_slice(&be[0..3]);
        }
        AsioSampleType::Int32LSB => {
            dst.copy_from_slice(&s32_msb.to_le_bytes());
        }
        AsioSampleType::Int32MSB => {
            dst.copy_from_slice(&s32_msb.to_be_bytes());
        }
        AsioSampleType::Int32LSB24 | AsioSampleType::Int32LSB20 | AsioSampleType::Int32LSB18 => {
            let val = if src_format == SampleFormat::DoP24 {
                // Keep exact unsigned DoP24 bits in [23..0] so 0x05/0xFA marker stays clean.
                i32::from_le_bytes([src[0], src[1], src[2], 0x00])
            } else {
                s32_msb >> 8
            };
            dst.copy_from_slice(&val.to_le_bytes());
        }
        AsioSampleType::Int32MSB24 | AsioSampleType::Int32MSB20 | AsioSampleType::Int32MSB18 => {
            let val = if src_format == SampleFormat::DoP24 {
                i32::from_le_bytes([src[0], src[1], src[2], 0x00])
            } else {
                s32_msb >> 8
            };
            dst.copy_from_slice(&val.to_be_bytes());
        }
        AsioSampleType::Int32LSB16 => {
            let val = s32_msb >> 16;
            dst.copy_from_slice(&val.to_le_bytes());
        }
        AsioSampleType::Int32MSB16 => {
            let val = s32_msb >> 16;
            dst.copy_from_slice(&val.to_be_bytes());
        }
        AsioSampleType::Float32LSB => {
            dst.copy_from_slice(&f32_val.to_le_bytes());
        }
        AsioSampleType::Float32MSB => {
            dst.copy_from_slice(&f32_val.to_be_bytes());
        }
        AsioSampleType::Float64LSB => {
            dst.copy_from_slice(&f64::from(f32_val).to_le_bytes());
        }
        AsioSampleType::Float64MSB => {
            dst.copy_from_slice(&f64::from(f32_val).to_be_bytes());
        }
        AsioSampleType::DsdInt8LSB1 | AsioSampleType::DsdInt8MSB1 | AsioSampleType::DsdInt8MSB8 => {
            dst.fill(0x69);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planar_deinterleave_pcm24_preserves_exact_bytes() {
        let interleaved = vec![
            0x11, 0x22, 0x33, 0xAA, 0xBB, 0xCC, // frame 0: L, R
            0x44, 0x55, 0x66, 0xDD, 0xEE, 0xFF, // frame 1: L, R
        ];
        let mut ch0 = vec![0u8; 6];
        let mut ch1 = vec![0u8; 6];
        let mut planes = [ch0.as_mut_slice(), ch1.as_mut_slice()];

        let res = deinterleave_block_to_asio_planes(
            &interleaved,
            SampleFormat::I24P,
            AsioSampleType::Int24LSB,
            2,
            2,
            &mut planes,
        );
        assert!(res.is_ok());
        assert_eq!(ch0, vec![0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);
        assert_eq!(ch1, vec![0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
    }

    #[test]
    fn planar_deinterleave_zero_pads_i16_and_i24_to_int32lsb_msb_aligned() {
        // I16 (-1 = 0xFFFF, +1 = 0x0001) -> Int32LSB ([0,0,FF,FF], [0,0,01,00])
        let s16 = [0xFFu8, 0xFF, 0x01, 0x00];
        let mut ch0 = vec![0u8; 4];
        let mut ch1 = vec![0u8; 4];
        let mut planes = [ch0.as_mut_slice(), ch1.as_mut_slice()];
        assert!(
            deinterleave_block_to_asio_planes(
                &s16,
                SampleFormat::I16,
                AsioSampleType::Int32LSB,
                2,
                1,
                &mut planes,
            )
            .is_ok()
        );
        assert_eq!(ch0, vec![0x00, 0x00, 0xFF, 0xFF]);
        assert_eq!(ch1, vec![0x00, 0x00, 0x01, 0x00]);

        // I24P negative sample (-1 = 0xFF,0xFF,0xFF) -> Int32LSB24 right-aligned sign-extended!
        let s24 = [0xFFu8, 0xFF, 0xFF, 0x11, 0x22, 0x33];
        let mut r0 = vec![0u8; 4];
        let mut r1 = vec![0u8; 4];
        let mut rplanes = [r0.as_mut_slice(), r1.as_mut_slice()];
        assert!(
            deinterleave_block_to_asio_planes(
                &s24,
                SampleFormat::I24P,
                AsioSampleType::Int32LSB24,
                2,
                1,
                &mut rplanes,
            )
            .is_ok()
        );
        assert_eq!(r0, vec![0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(r1, vec![0x11, 0x22, 0x33, 0x00]);
    }

    #[test]
    fn planar_deinterleave_native_dsd_handles_bit_order_and_k_asio_dsd_format() {
        assert_eq!(AsioSampleType::DsdInt8MSB8.io_format_type(), 1);
        assert_eq!(AsioSampleType::Int24LSB.io_format_type(), 0);

        let dsd = vec![0xA5, 0x5A, 0xF0, 0x0F]; // 1 frame stereo * 2 bytes/ch
        let mut ch0 = vec![0u8; 2];
        let mut ch1 = vec![0u8; 2];
        let mut planes = [ch0.as_mut_slice(), ch1.as_mut_slice()];

        let res = deinterleave_block_to_asio_planes(
            &dsd,
            SampleFormat::DsdRaw,
            AsioSampleType::DsdInt8LSB1,
            2,
            1,
            &mut planes,
        );
        assert!(res.is_ok());
        assert_eq!(ch0, vec![0xA5u8.reverse_bits(), 0x5Au8.reverse_bits()]);
        assert_eq!(ch1, vec![0xF0u8.reverse_bits(), 0x0Fu8.reverse_bits()]);
    }
}
