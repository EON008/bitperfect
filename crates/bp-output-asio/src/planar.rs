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

    /// Map a Steinberg `ASIOSampleType` to an equivalent `bp-engine` [`SampleFormat`] when lossless
    /// little-endian bit parity holds.
    #[must_use]
    pub const fn to_engine_format(self) -> Option<SampleFormat> {
        match self {
            Self::Int16LSB => Some(SampleFormat::I16),
            Self::Int24LSB => Some(SampleFormat::I24P),
            Self::Int32LSB24 => Some(SampleFormat::I24In32),
            Self::Int32LSB => Some(SampleFormat::I32),
            Self::Float32LSB => Some(SampleFormat::F32),
            Self::DsdInt8MSB8 | Self::DsdInt8MSB1 | Self::DsdInt8LSB1 => Some(SampleFormat::DsdRaw),
            _ => None,
        }
    }

    /// Map a `bp-engine` [`SampleFormat`] to preferred Steinberg ASIO sample type.
    #[must_use]
    pub const fn from_engine_format(fmt: SampleFormat) -> Option<Self> {
        match fmt {
            SampleFormat::I16 => Some(Self::Int16LSB),
            SampleFormat::I24P | SampleFormat::DoP24 => Some(Self::Int24LSB),
            SampleFormat::I24In32 => Some(Self::Int32LSB24),
            SampleFormat::I32 => Some(Self::Int32LSB),
            SampleFormat::F32 => Some(Self::Float32LSB),
            SampleFormat::DsdRaw => Some(Self::DsdInt8MSB8),
        }
    }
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

    if src_bps == dst_bps && src_format.container_bits() as usize == dst_bps * 8 {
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

    // Zero-padded 24-in-32 container -> Int24LSB or vice-versa without truncation.
    if matches!(src_format, SampleFormat::I24P | SampleFormat::DoP24) && dst_bps == 4 {
        for f in 0..frames {
            for (ch, plane) in planes.iter_mut().enumerate().take(channels) {
                let s_off = (f * channels + ch) * 3;
                let d_off = f * 4;
                plane[d_off] = 0x00;
                plane[d_off + 1..d_off + 4].copy_from_slice(&interleaved_src[s_off..s_off + 3]);
            }
        }
        return Ok(());
    }

    Err("Unsupported PCM-to-ASIO planar width mapping")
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
