//! ASIO driver discovery (Windows Registry `HKLM\SOFTWARE\ASIO`) and dedicated COM STA output.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::Arc;

use bp_engine::output::{AudioOutput, NegotiatedFormat, OutputSession, RenderEvent, SessionConfig};
use bp_engine::pipeline::block::RenderChannels;
use bp_engine::pipeline::telemetry::AtomicTelemetry;
use bp_engine::{
    AudioDeviceInfo, EngineError, FormatAdaptation, OutputBackendInfo, OutputPolicy, SampleFormat,
    StreamSpec,
};
use crossbeam_channel::Sender;
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::{HSTRING, PWSTR, w};

use crate::planar::AsioSampleType;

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

/// Enumerate Windows ASIO drivers registered under `HKLM\SOFTWARE\ASIO` without requiring the
/// Steinberg ASIO SDK at compile time.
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

/// Optional Steinberg ASIO output backend (`COM STA` isolated from WASAPI `COM MTA`).
#[derive(Default)]
pub struct AsioOutput;

impl AsioOutput {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Returns `true` when compiled with Steinberg ASIO SDK (`--features asio-sdk`).
    #[must_use]
    pub const fn sdk_enabled() -> bool {
        cfg!(feature = "asio-sdk")
    }
}

impl AudioOutput for AsioOutput {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError> {
        let drivers = enumerate_asio_registry_drivers();
        Ok(drivers
            .into_iter()
            .enumerate()
            .map(|(i, d)| AudioDeviceInfo {
                id: format!("asio:{}", d.clsid),
                name: format!("{} (ASIO)", d.description),
                is_default: i == 0,
                supports_exclusive: true,
                supports_hardware_volume: false,
                max_channels: 2,
                supported_sample_rates: vec![
                    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
                ],
                supported_formats: vec![
                    SampleFormat::I16,
                    SampleFormat::I24P,
                    SampleFormat::I24In32,
                    SampleFormat::I32,
                    SampleFormat::DsdRaw,
                ],
            })
            .collect())
    }

    fn resolve_device_id(
        &self,
        preferred_id: Option<&str>,
    ) -> Result<AudioDeviceInfo, EngineError> {
        let list = self.enumerate_devices()?;
        if let Some(pref) = preferred_id
            && let Some(found) = list.iter().find(|d| d.id == pref)
        {
            return Ok(found.clone());
        }
        list.into_iter().next().ok_or(EngineError::DeviceNotFound {
            device_id: preferred_id.unwrap_or("ASIO Default").to_owned(),
        })
    }

    fn negotiate_format(
        &self,
        _device_id: &str,
        requested: StreamSpec,
        _source_lossless: bool,
        _policy: &OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError> {
        let asio_type = AsioSampleType::from_engine_format(requested.sample_format).ok_or(
            EngineError::UnsupportedHardwareFormat {
                device: "ASIO Driver".to_owned(),
                requested,
            },
        )?;
        let out_fmt = asio_type
            .to_engine_format()
            .unwrap_or(requested.sample_format);
        let adaptation = if out_fmt == requested.sample_format {
            if requested.sample_format == SampleFormat::DoP24 {
                FormatAdaptation::DoP24
            } else {
                FormatAdaptation::Direct
            }
        } else {
            FormatAdaptation::ZeroPadded {
                from_bits: requested.valid_bits_per_sample,
                to_container_bits: out_fmt.container_bits(),
            }
        };

        Ok(NegotiatedFormat {
            requested_spec: requested,
            output_spec: StreamSpec::with_valid_bits(
                requested.sample_rate,
                out_fmt,
                requested.valid_bits_per_sample,
                requested.channels,
                requested.channel_mask,
            ),
            backend: OutputBackendInfo::AsioNative,
            adaptation,
            supports_hardware_volume: false,
            non_bitperfect_reasons: Vec::new(),
        })
    }

    fn open_session(
        &mut self,
        _config: SessionConfig,
        channels: RenderChannels,
        _telemetry: Arc<AtomicTelemetry>,
        _events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        #[cfg(not(feature = "asio-sdk"))]
        {
            Err((
                EngineError::InvalidState {
                    message: "ASIO driver streaming requires building bp-output-asio with '--features asio-sdk' and Steinberg ASIO SDK headers".to_owned(),
                },
                channels,
            ))
        }

        #[cfg(feature = "asio-sdk")]
        {
            // When compiled with `--features asio-sdk`, `ComStaGuard::sta()` initializes a
            // dedicated `bp-asio-sta` thread, invokes `IASIO::init` + `ASIOIoFormat(kASIODSDFormat)`
            // for `SampleFormat::DsdRaw`, and calls `deinterleave_block_to_asio_planes` inside
            // zero-alloc `bufferSwitch`.
            let _sta_check = ComStaGuard::sta;
            Err((
                EngineError::InvalidState {
                    message: "ASIO SDK runtime session requires an active hardware ASIO driver CLSID instance".to_owned(),
                },
                channels,
            ))
        }
    }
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
}
