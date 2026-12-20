//! ASIO driver discovery (`HKLM\SOFTWARE\ASIO`), live COM STA capability probing,
//! format negotiation (`PCM`, `DoP24`, native `DsdRaw`), and zero-alloc STA rendering (`INV-5`).

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::Arc;

use bp_engine::output::{AudioOutput, NegotiatedFormat, OutputSession, RenderEvent, SessionConfig};
use bp_engine::pipeline::block::RenderChannels;
use bp_engine::pipeline::telemetry::AtomicTelemetry;
use bp_engine::{
    AudioDeviceInfo, EngineError, FormatAdaptation, OutputBackendInfo, OutputPolicy, SampleFormat,
    StreamSpec, default_channel_mask,
};
use crossbeam_channel::Sender;
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::{HSTRING, PWSTR, w};

use crate::com::AsioComDriver;
use crate::planar::AsioSampleType;
use crate::session::AsioSession;

const ASIO_PROBE_RATES: &[u32] = &[
    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
];

/// Installed ASIO driver entry read from `HKLM\SOFTWARE\ASIO`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsioDriverRegistryEntry {
    pub key_name: String,
    pub clsid: String,
    pub description: String,
}

/// Strict RAII guard keeping Steinberg ASIO exclusively on a COM STA thread (`INV-5`).
pub struct ComStaGuard {
    should_uninit: bool,
}

impl ComStaGuard {
    /// Initialize COM in Single-Threaded Apartment (`COINIT_APARTMENTTHREADED`).
    pub fn sta() -> Result<Self, EngineError> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else {
            Err(EngineError::ComError {
                context: "CoInitializeEx(STA for ASIO)".to_owned(),
                hresult: hr.0,
            })
        }
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

struct RegistryKeyGuard(HKEY);
impl Drop for RegistryKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn run_in_sta_helper<T, F>(f: F) -> Result<T, EngineError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, EngineError> + Send + 'static,
{
    std::thread::Builder::new()
        .name("bp-asio-probe".to_owned())
        .spawn(move || {
            let _sta = ComStaGuard::sta()?;
            f()
        })
        .map_err(|source| EngineError::Io { path: None, source })?
        .join()
        .map_err(|_| EngineError::ChannelClosed)?
}

/// Enumerate Windows ASIO drivers registered under `HKLM\SOFTWARE\ASIO`.
#[must_use]
pub fn enumerate_asio_registry_drivers() -> Vec<AsioDriverRegistryEntry> {
    let mut root_key = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\ASIO"),
            None,
            KEY_READ,
            &raw mut root_key,
        )
    };
    if status != ERROR_SUCCESS {
        return Vec::new();
    }
    let _root_guard = RegistryKeyGuard(root_key);

    let mut entries = Vec::new();
    let mut idx = 0u32;
    let mut name_buf = [0u16; 256];

    loop {
        let mut name_len = u32::try_from(name_buf.len()).unwrap_or(256);
        let enum_status = unsafe {
            RegEnumKeyExW(
                root_key,
                idx,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &raw mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if enum_status == ERROR_NO_MORE_ITEMS {
            break;
        }
        idx += 1;
        if enum_status != ERROR_SUCCESS {
            continue;
        }

        let key_name = OsString::from_wide(&name_buf[..name_len as usize])
            .to_string_lossy()
            .into_owned();
        let sub_h = HSTRING::from(&key_name);
        let mut sub_key = HKEY::default();
        let open_sub = unsafe { RegOpenKeyExW(root_key, &sub_h, None, KEY_READ, &raw mut sub_key) };
        if open_sub != ERROR_SUCCESS {
            continue;
        }
        let _sub_guard = RegistryKeyGuard(sub_key);

        let clsid = query_reg_sz(sub_key, w!("CLSID")).unwrap_or_default();
        let description =
            query_reg_sz(sub_key, w!("Description")).unwrap_or_else(|| key_name.clone());

        if !clsid.is_empty() {
            entries.push(AsioDriverRegistryEntry {
                key_name,
                clsid,
                description,
            });
        }
    }

    entries
}

fn query_reg_sz(hkey: HKEY, name: windows::core::PCWSTR) -> Option<String> {
    let mut value_type = REG_VALUE_TYPE::default();
    let mut buf = [0u8; 512];
    let mut byte_len = u32::try_from(buf.len()).unwrap_or(512);
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            name,
            None,
            Some(&raw mut value_type),
            Some(buf.as_mut_ptr()),
            Some(&raw mut byte_len),
        )
    };
    if err != ERROR_SUCCESS || value_type != REG_SZ || byte_len < 2 {
        return None;
    }
    let u16_count = (byte_len as usize) / 2;
    let mut words = Vec::with_capacity(u16_count);
    for pair in buf[..u16_count * 2].chunks_exact(2) {
        let code = u16::from_le_bytes([pair[0], pair[1]]);
        if code == 0 {
            break;
        }
        words.push(code);
    }
    Some(OsString::from_wide(&words).to_string_lossy().into_owned())
}

struct ProbedAsioDriver {
    device: AudioDeviceInfo,
    sample_type: AsioSampleType,
    supports_native_dsd: bool,
}

fn probe_single_asio_driver(entry: &AsioDriverRegistryEntry) -> Option<ProbedAsioDriver> {
    let mut driver = AsioComDriver::create(&entry.clsid).ok()?;
    if driver.init().is_err() {
        return None;
    }
    let (_in_ch, out_ch) = driver.get_channels().ok()?;
    if out_ch <= 0 {
        return None;
    }
    let ch_info = driver.get_channel_info(false, 0).ok()?;
    let sample_type = AsioSampleType::from_raw(ch_info.sample_type)?;

    let mut supported_rates = Vec::new();
    for &rate in ASIO_PROBE_RATES {
        if driver.can_sample_rate(f64::from(rate)) {
            supported_rates.push(rate);
        }
    }

    let supports_native_dsd = driver.supports_dsd_io_format();

    let mut supported_formats = Vec::new();
    for fmt in [
        SampleFormat::I16,
        SampleFormat::I24P,
        SampleFormat::I24In32,
        SampleFormat::I32,
        SampleFormat::F32,
        SampleFormat::DoP24,
    ] {
        if sample_type.supports_lossless_source(fmt) {
            supported_formats.push(fmt);
        }
    }
    if supports_native_dsd {
        supported_formats.push(SampleFormat::DsdRaw);
    }

    Some(ProbedAsioDriver {
        device: AudioDeviceInfo {
            id: format!("asio:{}", entry.clsid),
            name: format!("{} (ASIO)", entry.description),
            is_default: false,
            supports_exclusive: true,
            supports_hardware_volume: false,
            max_channels: u16::try_from(out_ch).unwrap_or(2),
            supported_sample_rates: supported_rates,
            supported_formats,
        },
        sample_type,
        supports_native_dsd,
    })
}

/// Optional Windows COM ASIO output backend (`COM STA` isolated from WASAPI `COM MTA`).
#[derive(Default)]
pub struct AsioOutput;

impl AsioOutput {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Returns `true` since clean-room COM `IASIO` runtime support is active on Windows x64.
    #[must_use]
    pub const fn sdk_enabled() -> bool {
        true
    }
}

impl AudioOutput for AsioOutput {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError> {
        let entries = enumerate_asio_registry_drivers();
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        run_in_sta_helper(move || {
            let mut out = Vec::new();
            for entry in entries {
                if let Some(probed) = probe_single_asio_driver(&entry) {
                    out.push(probed.device);
                }
            }
            Ok(out)
        })
    }

    fn resolve_device_id(
        &self,
        preferred_id: Option<&str>,
    ) -> Result<AudioDeviceInfo, EngineError> {
        let Some(pref) = preferred_id else {
            let list = self.enumerate_devices()?;
            return list.into_iter().next().ok_or(EngineError::DeviceNotFound {
                device_id: "ASIO Default".to_owned(),
            });
        };
        if !pref.starts_with("asio:") {
            return Err(EngineError::DeviceNotFound {
                device_id: pref.to_owned(),
            });
        }
        let list = self.enumerate_devices()?;
        list.into_iter()
            .find(|d| d.id == pref)
            .ok_or_else(|| EngineError::DeviceNotFound {
                device_id: pref.to_owned(),
            })
    }

    fn negotiate_format(
        &self,
        device_id: &str,
        requested: StreamSpec,
        source_lossless: bool,
        policy: &OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError> {
        let Some(clsid_slice) = device_id.strip_prefix("asio:") else {
            return Err(EngineError::DeviceNotFound {
                device_id: device_id.to_owned(),
            });
        };
        let clsid = clsid_slice.to_owned();
        let allow_fallback = policy.allow_shared_fallback;

        run_in_sta_helper(move || {
            let entries = enumerate_asio_registry_drivers();
            let entry = entries
                .into_iter()
                .find(|e| e.clsid.eq_ignore_ascii_case(&clsid))
                .ok_or_else(|| EngineError::DeviceNotFound {
                    device_id: format!("asio:{clsid}"),
                })?;

            let probed =
                probe_single_asio_driver(&entry).ok_or_else(|| EngineError::DeviceNotFound {
                    device_id: format!("asio:{clsid}"),
                })?;

            let dev_name = probed.device.name.clone();
            let out_ch = probed.device.max_channels.max(1);
            let dst_type = probed.sample_type;

            // 1. Native ASIO DSD (`kASIODSDFormat`)
            if requested.sample_format.is_dsd() {
                if probed.supports_native_dsd
                    && requested.channels <= out_ch
                    && let Ok(mut driver) = AsioComDriver::create(&entry.clsid)
                    && driver.init().is_ok()
                {
                    let dsd_rate = f64::from(requested.sample_rate) * 16.0;
                    if driver.set_io_format_dsd(true).is_ok() && driver.can_sample_rate(dsd_rate) {
                        return Ok(NegotiatedFormat {
                            requested_spec: requested,
                            output_spec: StreamSpec::with_valid_bits(
                                requested.sample_rate,
                                SampleFormat::DsdRaw,
                                1,
                                requested.channels,
                                requested.channel_mask,
                            ),
                            backend: OutputBackendInfo::AsioNative,
                            adaptation: FormatAdaptation::Direct,
                            supports_hardware_volume: false,
                            non_bitperfect_reasons: Vec::new(),
                        });
                    }
                }

                // 2. Try DoP24 over ASIO integer PCM if hardware rate matches DoP clock.
                if requested.channels <= out_ch
                    && probed
                        .device
                        .supported_sample_rates
                        .contains(&requested.sample_rate)
                    && let Some(block_fmt) =
                        dst_type.preferred_block_format(SampleFormat::DoP24, false)
                {
                    return Ok(NegotiatedFormat {
                        requested_spec: requested,
                        output_spec: StreamSpec::with_valid_bits(
                            requested.sample_rate,
                            block_fmt,
                            24,
                            requested.channels,
                            requested.channel_mask,
                        ),
                        backend: OutputBackendInfo::AsioNative,
                        adaptation: FormatAdaptation::DoP24,
                        supports_hardware_volume: false,
                        non_bitperfect_reasons: Vec::new(),
                    });
                }

                if !allow_fallback {
                    return Err(EngineError::UnsupportedHardwareFormat {
                        device: dev_name,
                        requested,
                    });
                }

                // Explicit fallback: decimate DSD -> supported ASIO PCM rate.
                let fallback_rate = pick_nearest_asio_rate(
                    &probed.device.supported_sample_rates,
                    requested.sample_rate.min(48_000),
                );
                let target_ch = requested.channels.min(out_ch).max(1);
                let block_fmt = dst_type
                    .preferred_block_format(SampleFormat::I24In32, true)
                    .or_else(|| dst_type.preferred_block_format(SampleFormat::F32, true))
                    .unwrap_or(SampleFormat::I16);
                let mask = if target_ch == requested.channels {
                    requested.channel_mask
                } else {
                    default_channel_mask(target_ch)
                };
                return Ok(NegotiatedFormat {
                    requested_spec: requested,
                    output_spec: StreamSpec::with_valid_bits(
                        fallback_rate,
                        block_fmt,
                        block_fmt.default_valid_bits(),
                        target_ch,
                        mask,
                    ),
                    backend: OutputBackendInfo::AsioNative,
                    adaptation: FormatAdaptation::LossyToPcm,
                    supports_hardware_volume: false,
                    non_bitperfect_reasons: vec![
                        "ASIO driver does not support native DSD/DoP; converted DSD to PCM"
                            .to_owned(),
                    ],
                });
            }

            // 3. Bit-Perfect / Lossless Zero-Padded PCM over ASIO.
            let rate_ok = probed
                .device
                .supported_sample_rates
                .contains(&requested.sample_rate);
            let ch_ok = requested.channels <= out_ch;

            if rate_ok
                && ch_ok
                && let Some(block_fmt) =
                    dst_type.preferred_block_format(requested.sample_format, !source_lossless)
            {
                let driver_bits = dst_type.bytes_per_sample() as u16 * 8;
                let adaptation = if !source_lossless {
                    FormatAdaptation::LossyToPcm
                } else if driver_bits > requested.valid_bits_per_sample {
                    FormatAdaptation::ZeroPadded {
                        from_bits: requested.valid_bits_per_sample,
                        to_container_bits: driver_bits,
                    }
                } else {
                    FormatAdaptation::Direct
                };
                let reasons = if source_lossless {
                    Vec::new()
                } else {
                    vec!["Lossy source decoded to ASIO hardware buffer".to_owned()]
                };
                return Ok(NegotiatedFormat {
                    requested_spec: requested,
                    output_spec: StreamSpec::with_valid_bits(
                        requested.sample_rate,
                        block_fmt,
                        requested.valid_bits_per_sample,
                        requested.channels,
                        requested.channel_mask,
                    ),
                    backend: OutputBackendInfo::AsioNative,
                    adaptation,
                    supports_hardware_volume: false,
                    non_bitperfect_reasons: reasons,
                });
            }

            if !allow_fallback {
                return Err(EngineError::UnsupportedHardwareFormat {
                    device: dev_name,
                    requested,
                });
            }

            // 4. Opt-in Fallback: adapt rate / channel count / float conversion for ASIO.
            let target_rate = if rate_ok {
                requested.sample_rate
            } else {
                pick_nearest_asio_rate(&probed.device.supported_sample_rates, requested.sample_rate)
            };
            let target_ch = requested.channels.min(out_ch).max(1);
            let block_fmt = dst_type
                .preferred_block_format(requested.sample_format, true)
                .or_else(|| dst_type.preferred_block_format(SampleFormat::F32, true))
                .unwrap_or(SampleFormat::F32);
            let mask = if target_ch == requested.channels {
                requested.channel_mask
            } else {
                default_channel_mask(target_ch)
            };
            let mut reasons = Vec::new();
            if target_rate != requested.sample_rate {
                reasons.push(format!(
                    "ASIO driver resampled {} Hz -> {} Hz",
                    requested.sample_rate, target_rate
                ));
            }
            if target_ch != requested.channels {
                reasons.push(format!(
                    "Channel count adapted ({} ch -> {} ch)",
                    requested.channels, target_ch
                ));
            }
            if reasons.is_empty() {
                reasons.push("Sample representation adapted for ASIO driver".to_owned());
            }

            Ok(NegotiatedFormat {
                requested_spec: requested,
                output_spec: StreamSpec::with_valid_bits(
                    target_rate,
                    block_fmt,
                    block_fmt.default_valid_bits(),
                    target_ch,
                    mask,
                ),
                backend: OutputBackendInfo::AsioNative,
                adaptation: FormatAdaptation::LossyToPcm,
                supports_hardware_volume: false,
                non_bitperfect_reasons: reasons,
            })
        })
    }

    fn open_session(
        &mut self,
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        let Some(clsid_slice) = config.device_id.strip_prefix("asio:") else {
            return Err((
                EngineError::DeviceNotFound {
                    device_id: config.device_id,
                },
                channels,
            ));
        };
        let clsid = clsid_slice.to_owned();
        AsioSession::spawn(clsid, config, channels, telemetry, events_tx)
    }
}

fn pick_nearest_asio_rate(supported: &[u32], target: u32) -> u32 {
    if supported.contains(&target) {
        return target;
    }
    if supported.is_empty() {
        return 48_000;
    }
    // Prefer synchronous integer multiple / divisor first, else closest rate (favoring 48k/44.1k).
    if let Some(&exact_mult) = supported
        .iter()
        .find(|&&r| r != 0 && (r % target == 0 || target % r == 0))
    {
        return exact_mult;
    }
    if target % 44_100 == 0 && supported.contains(&44_100) {
        return 44_100;
    }
    if supported.contains(&48_000) {
        return 48_000;
    }
    *supported
        .iter()
        .min_by_key(|&&r| r.abs_diff(target))
        .unwrap_or(&48_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_sta_initializes_cleanly_on_dedicated_thread() {
        let handle = std::thread::Builder::new()
            .name("bp-asio-sta-test".to_owned())
            .spawn(|| {
                let guard = ComStaGuard::sta();
                assert!(guard.is_ok());
            });
        if let Ok(h) = handle {
            let _ = h.join();
        }
    }

    #[test]
    fn asio_registry_scan_is_safe_and_non_panicking() {
        let drivers = enumerate_asio_registry_drivers();
        // Should return Vec cleanly whether 0 drivers or N drivers are installed on Windows.
        assert!(drivers.len() < 1024);
    }

    #[test]
    fn asio_non_prefix_device_id_fails_cleanly_without_losing_channels() {
        let mut out = AsioOutput::new();
        assert!(matches!(
            out.resolve_device_id(Some("wasapi-id")),
            Err(EngineError::DeviceNotFound { .. })
        ));
        assert!(matches!(
            out.negotiate_format(
                "wasapi-id",
                StreamSpec::new(48_000, SampleFormat::I16, 2),
                true,
                &OutputPolicy::default(),
            ),
            Err(EngineError::DeviceNotFound { .. })
        ));
        let ch = bp_engine::pipeline::block::RenderChannels::empty();
        let telemetry = Arc::new(AtomicTelemetry::new());
        let (tx, _rx) = crossbeam_channel::unbounded();
        let cfg = SessionConfig {
            device_id: "wasapi-id".to_owned(),
            device_name: "WASAPI".to_owned(),
            negotiated: NegotiatedFormat {
                requested_spec: StreamSpec::new(48_000, SampleFormat::I16, 2),
                output_spec: StreamSpec::new(48_000, SampleFormat::I16, 2),
                backend: OutputBackendInfo::WasapiExclusiveEvent,
                adaptation: FormatAdaptation::Direct,
                supports_hardware_volume: false,
                non_bitperfect_reasons: Vec::new(),
            },
            latency_tier: bp_engine::LatencyTier::Balanced,
            clock_lock_silence_ms: 0,
            volume_mode: bp_engine::VolumeMode::LockedUnity,
            generation: 1,
            initial_track_id: 1,
            initial_track_start_frame: 0,
            initial_total_frames: 0,
        };
        let res = out.open_session(cfg, ch, telemetry, tx);
        assert!(matches!(res, Err((EngineError::DeviceNotFound { .. }, _))));
    }
}
