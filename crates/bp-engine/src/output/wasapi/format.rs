//! Windows `WAVEFORMATEXTENSIBLE` builder, `HRESULT` mapper, and ordered Exclusive probe rules.

use std::mem::size_of;

use windows::Win32::Media::Audio::{
    AUDCLNT_E_BUFDURATION_PERIOD_NOT_EQUAL, AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED,
    AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
    AUDCLNT_E_INVALID_DEVICE_PERIOD, AUDCLNT_E_UNSUPPORTED_FORMAT, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::core::HRESULT;

use crate::core::{EngineError, FormatAdaptation, SampleFormat, StreamSpec};

/// Construct a Windows `WAVEFORMATEXTENSIBLE` structure from `StreamSpec`.
#[must_use]
pub fn build_waveformat_extensible(spec: StreamSpec) -> WAVEFORMATEXTENSIBLE {
    let bits_per_sample = spec.sample_format.container_bits();
    let block_align = u16::try_from(spec.block_align()).unwrap_or(u16::MAX);
    let avg_bytes_per_sec = u32::try_from(spec.bytes_per_second()).unwrap_or(u32::MAX);
    let sub_format = if spec.sample_format.is_float() {
        KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
    } else {
        KSDATAFORMAT_SUBTYPE_PCM
    };

    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: spec.channels,
            nSamplesPerSec: spec.sample_rate,
            nAvgBytesPerSec: avg_bytes_per_sec,
            nBlockAlign: block_align,
            wBitsPerSample: bits_per_sample,
            cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: windows::Win32::Media::Audio::WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: spec.valid_bits_per_sample.min(bits_per_sample),
        },
        dwChannelMask: spec.channel_mask,
        SubFormat: sub_format,
    }
}

/// Standard candidate probe list in strict lossless bit-perfect priority order (`audio-pipeline.md` §4.1).
#[must_use]
pub fn ordered_exclusive_probe_candidates(
    requested: StreamSpec,
    source_lossless: bool,
) -> Vec<(StreamSpec, FormatAdaptation, Vec<String>)> {
    let mut out = Vec::new();
    let sr = requested.sample_rate;
    let ch = requested.channels;
    let mask = requested.channel_mask;
    let vbits = requested.valid_bits_per_sample;

    match requested.sample_format {
        SampleFormat::DoP24 => {
            // DoP v1.1 carries 24-bit words with 0x05/0xFA MSB markers; never alter bit depth.
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I24P, 24, ch, mask),
                FormatAdaptation::DoP24,
                Vec::new(),
            ));
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I24In32, 24, ch, mask),
                FormatAdaptation::DoP24,
                Vec::new(),
            ));
        }
        SampleFormat::DsdRaw => {
            // Native 1-bit DSD is handled by ASIO; never routed through WASAPI PCM.
        }
        SampleFormat::I16 => {
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I16, vbits.min(16), ch, mask),
                FormatAdaptation::Direct,
                Vec::new(),
            ));
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I24In32, vbits.min(16), ch, mask),
                FormatAdaptation::ZeroPadded {
                    from_bits: vbits.min(16),
                    to_container_bits: 32,
                },
                Vec::new(),
            ));
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I32, vbits.min(16), ch, mask),
                FormatAdaptation::ZeroPadded {
                    from_bits: vbits.min(16),
                    to_container_bits: 32,
                },
                Vec::new(),
            ));
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I24P, vbits.min(16), ch, mask),
                FormatAdaptation::ZeroPadded {
                    from_bits: vbits.min(16),
                    to_container_bits: 24,
                },
                Vec::new(),
            ));
        }
        SampleFormat::I24P => {
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I24P, vbits.min(24), ch, mask),
                FormatAdaptation::Direct,
                Vec::new(),
            ));
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I24In32, vbits.min(24), ch, mask),
                FormatAdaptation::ZeroPadded {
                    from_bits: vbits.min(24),
                    to_container_bits: 32,
                },
                Vec::new(),
            ));
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I32, vbits.min(24), ch, mask),
                FormatAdaptation::ZeroPadded {
                    from_bits: vbits.min(24),
                    to_container_bits: 32,
                },
                Vec::new(),
            ));
        }
        SampleFormat::I24In32 => {
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I24In32, vbits.min(24), ch, mask),
                FormatAdaptation::Direct,
                Vec::new(),
            ));
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I32, vbits.min(24), ch, mask),
                FormatAdaptation::ZeroPadded {
                    from_bits: vbits.min(24),
                    to_container_bits: 32,
                },
                Vec::new(),
            ));
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I24P, vbits.min(24), ch, mask),
                FormatAdaptation::Direct,
                Vec::new(),
            ));
        }
        SampleFormat::I32 => {
            // INV-1: 32-bit integer PCM must never silently truncate to 24-bit or 16-bit.
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::I32, 32, ch, mask),
                FormatAdaptation::Direct,
                Vec::new(),
            ));
        }
        SampleFormat::F32 => {
            out.push((
                StreamSpec::with_valid_bits(sr, SampleFormat::F32, 32, ch, mask),
                FormatAdaptation::Direct,
                Vec::new(),
            ));
            if !source_lossless {
                let reasons =
                    vec!["Lossy float decoder converted to hardware integer PCM".to_owned()];
                out.push((
                    StreamSpec::with_valid_bits(sr, SampleFormat::I24In32, 24, ch, mask),
                    FormatAdaptation::LossyToPcm,
                    reasons.clone(),
                ));
                out.push((
                    StreamSpec::with_valid_bits(sr, SampleFormat::I32, 32, ch, mask),
                    FormatAdaptation::LossyToPcm,
                    reasons.clone(),
                ));
                out.push((
                    StreamSpec::with_valid_bits(sr, SampleFormat::I16, 16, ch, mask),
                    FormatAdaptation::LossyToPcm,
                    reasons,
                ));
            }
        }
    }

    out
}

/// Convert a Windows `HRESULT` into our structured `EngineError` diagnostics (`audio-pipeline.md` §4.4).
#[must_use]
pub fn map_hresult(hr: HRESULT, context: &str, device_name: &str, spec: StreamSpec) -> EngineError {
    if hr == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED {
        EngineError::BufferSizeNotAligned
    } else if hr == AUDCLNT_E_DEVICE_INVALIDATED {
        EngineError::DeviceInvalidated
    } else if hr == AUDCLNT_E_DEVICE_IN_USE {
        EngineError::DeviceInUse
    } else if hr == AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED {
        EngineError::ExclusiveModeNotAllowed
    } else if hr == AUDCLNT_E_UNSUPPORTED_FORMAT {
        EngineError::UnsupportedHardwareFormat {
            device: device_name.to_owned(),
            requested: spec,
        }
    } else if hr == AUDCLNT_E_INVALID_DEVICE_PERIOD || hr == AUDCLNT_E_BUFDURATION_PERIOD_NOT_EQUAL
    {
        EngineError::InvalidDevicePeriod
    } else {
        EngineError::ComError {
            context: context.to_owned(),
            hresult: hr.0,
        }
    }
}

/// Convert `windows::core::Error` into `EngineError`.
#[must_use]
pub fn map_win_err(
    err: &windows::core::Error,
    context: &str,
    device_name: &str,
    spec: StreamSpec,
) -> EngineError {
    map_hresult(err.code(), context, device_name, spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_order_never_truncates_i32_and_zero_pads_i24_cleanly() {
        let i32_spec = StreamSpec::new(192_000, SampleFormat::I32, 2);
        let c32 = ordered_exclusive_probe_candidates(i32_spec, true);
        assert_eq!(c32.len(), 1);
        assert_eq!(c32[0].0.sample_format, SampleFormat::I32);

        let i24_spec = StreamSpec::new(96_000, SampleFormat::I24P, 2);
        let c24 = ordered_exclusive_probe_candidates(i24_spec, true);
        assert_eq!(c24.len(), 3);
        assert_eq!(c24[0].0.sample_format, SampleFormat::I24P);
        assert_eq!(c24[1].0.sample_format, SampleFormat::I24In32);
        assert_eq!(c24[2].0.sample_format, SampleFormat::I32);
    }

    #[test]
    fn waveformat_extensible_matches_spec_math() {
        let spec = StreamSpec::with_valid_bits(96_000, SampleFormat::I24In32, 24, 2, 0x3);
        let wfx = build_waveformat_extensible(spec);
        assert_eq!({ wfx.Format.nSamplesPerSec }, 96_000);
        assert_eq!({ wfx.Format.wBitsPerSample }, 32);
        assert_eq!({ wfx.Format.nBlockAlign }, 8);
        assert_eq!({ wfx.Format.nAvgBytesPerSec }, 768_000);
        assert_eq!(unsafe { wfx.Samples.wValidBitsPerSample }, 24);
        assert_eq!({ wfx.dwChannelMask }, 0x3);
    }
}
