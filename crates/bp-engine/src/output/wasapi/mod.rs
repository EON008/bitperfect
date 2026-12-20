//! Windows Core Audio / WASAPI Exclusive & Shared output implementation (`windows` crate).

pub mod backend;
pub mod format;
pub mod session;
pub mod watcher;

use std::sync::Arc;

use crossbeam_channel::Sender;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_SHAREMODE_EXCLUSIVE,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    DEVICE_STATE_ACTIVE, ENDPOINT_HARDWARE_SUPPORT_VOLUME, IAudioClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole,
    eMultimedia, eRender,
};
use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::core::{HRESULT, HSTRING};

use crate::core::{
    AudioDeviceInfo, EngineError, FormatAdaptation, OutputBackendInfo, OutputModePreference,
    OutputPolicy, SampleFormat, StreamSpec, default_channel_mask,
};
use crate::output::traits::{
    AudioOutput, NegotiatedFormat, OutputSession, RenderEvent, SessionConfig,
};
use crate::output::wasapi::format::{
    build_waveformat_extensible, map_hresult, ordered_exclusive_probe_candidates,
};
use crate::output::wasapi::session::WasapiSession;
use crate::pipeline::block::RenderChannels;
use crate::pipeline::telemetry::AtomicTelemetry;

const S_OK_HR: HRESULT = HRESULT(0);
const STANDARD_PROBE_RATES: &[u32] = &[
    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
];
const STANDARD_PROBE_FORMATS: &[SampleFormat] = &[
    SampleFormat::I16,
    SampleFormat::I24P,
    SampleFormat::I24In32,
    SampleFormat::I32,
    SampleFormat::F32,
];

/// Primary Windows WASAPI output backend.
#[derive(Default)]
pub struct WasapiOutput;

impl WasapiOutput {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

/// Execute `f` inside a temporary COM MTA apartment on a helper thread so caller threads (e.g.
/// Tauri's `STA` main thread or Tokio workers) NEVER risk `RPC_E_CHANGED_MODE` (INV-5).
fn run_in_mta_helper<T, F>(f: F) -> Result<T, EngineError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, EngineError> + Send + 'static,
{
    std::thread::Builder::new()
        .name("bp-wasapi-probe".to_owned())
        .spawn(move || unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr.is_err() {
                return Err(EngineError::ComError {
                    context: "CoInitializeEx(MTA) helper".to_owned(),
                    hresult: hr.0,
                });
            }
            let result = f();
            CoUninitialize();
            result
        })
        .map_err(|source| EngineError::Io { path: None, source })?
        .join()
        .map_err(|_| EngineError::ChannelClosed)?
}

fn read_device_id(device: &IMMDevice) -> Result<String, EngineError> {
    unsafe {
        let pwstr = device.GetId().map_err(|e| EngineError::ComError {
            context: "IMMDevice::GetId".to_owned(),
            hresult: e.code().0,
        })?;
        let id = pwstr.to_string().map_err(|_| EngineError::InvalidState {
            message: "Invalid UTF-16 device ID".to_owned(),
        });
        CoTaskMemFree(Some(pwstr.0.cast()));
        id
    }
}

fn read_device_friendly_name(device: &IMMDevice, fallback: &str) -> String {
    unsafe {
        let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
            return fallback.to_owned();
        };
        let Ok(mut prop) = store.GetValue(&PKEY_Device_FriendlyName) else {
            return fallback.to_owned();
        };
        let name = if prop.Anonymous.Anonymous.vt == VT_LPWSTR {
            prop.Anonymous
                .Anonymous
                .Anonymous
                .pwszVal
                .to_string()
                .unwrap_or_else(|_| fallback.to_owned())
        } else {
            fallback.to_owned()
        };
        let _ = PropVariantClear(&mut prop);
        name
    }
}

fn parse_mix_format_ptr(mix_ptr: *const WAVEFORMATEX) -> Option<StreamSpec> {
    if mix_ptr.is_null() {
        return None;
    }
    unsafe {
        let wfx = &*mix_ptr;
        let channels = wfx.nChannels.max(1);
        let rate = wfx.nSamplesPerSec.max(8_000);
        let tag = wfx.wFormatTag;
        let bits = wfx.wBitsPerSample;

        if tag == 0xFFFE && wfx.cbSize >= 22 {
            // WAVE_FORMAT_EXTENSIBLE
            let ext = &*mix_ptr.cast::<WAVEFORMATEXTENSIBLE>();
            let sub = ext.SubFormat;
            let valid = ext.Samples.wValidBitsPerSample;
            let mask = if ext.dwChannelMask != 0 {
                ext.dwChannelMask
            } else {
                default_channel_mask(channels)
            };
            let fmt = if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                SampleFormat::F32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                match (bits, valid) {
                    (16, _) => SampleFormat::I16,
                    (24, _) => SampleFormat::I24P,
                    (32, 1..=24) => SampleFormat::I24In32,
                    (32, _) => SampleFormat::I32,
                    _ => SampleFormat::I16,
                }
            } else {
                SampleFormat::F32
            };
            let valid_bits = if valid > 0 && valid <= fmt.container_bits() {
                valid
            } else {
                fmt.default_valid_bits()
            };
            Some(StreamSpec::with_valid_bits(
                rate, fmt, valid_bits, channels, mask,
            ))
        } else {
            let fmt = if tag == 3 {
                SampleFormat::F32
            } else {
                match bits {
                    16 => SampleFormat::I16,
                    24 => SampleFormat::I24P,
                    32 => SampleFormat::I32,
                    _ => SampleFormat::F32,
                }
            };
            Some(StreamSpec::new(rate, fmt, channels))
        }
    }
}

fn inspect_device_info(
    device: &IMMDevice,
    default_id: Option<&str>,
) -> Result<AudioDeviceInfo, EngineError> {
    let id = read_device_id(device)?;
    let name = read_device_friendly_name(device, &id);
    let is_default = default_id.is_some_and(|def| def == id);

    let supports_hardware_volume = unsafe {
        device
            .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
            .ok()
            .and_then(|vol| vol.QueryHardwareSupport().ok())
            .is_some_and(|mask| (mask & ENDPOINT_HARDWARE_SUPPORT_VOLUME) != 0)
    };

    let mut supported_rates = Vec::new();
    let mut supported_formats = Vec::new();
    let mut supports_exclusive = false;
    let mut max_channels = 2u16;
    let mut mix_spec: Option<StreamSpec> = None;
    let mut probe_specs: Vec<StreamSpec> = Vec::new();

    if let Ok(client) = unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) } {
        if let Ok(mix_ptr) = unsafe { client.GetMixFormat() } {
            if !mix_ptr.is_null() {
                mix_spec = parse_mix_format_ptr(mix_ptr);
                unsafe {
                    max_channels = (*mix_ptr).nChannels.max(1);
                    CoTaskMemFree(Some(mix_ptr.cast()));
                }
            }
        }

        // Probe stereo (2ch), device native mix channel count (e.g. 6ch/8ch/1ch), and mono (1ch)
        // so mono headsets and surround HDMI/AVRs accurately report Exclusive support.
        let mut ch_candidates = Vec::new();
        for ch in [2u16, max_channels, 1u16] {
            if !ch_candidates.contains(&ch) {
                ch_candidates.push(ch);
            }
        }

        for &fmt in STANDARD_PROBE_FORMATS {
            let mut fmt_supported = false;
            for &ch in &ch_candidates {
                for &rate in STANDARD_PROBE_RATES {
                    let spec = StreamSpec::new(rate, fmt, ch);
                    let wfx = build_waveformat_extensible(spec);
                    let hr = unsafe {
                        client.IsFormatSupported(
                            AUDCLNT_SHAREMODE_EXCLUSIVE,
                            (&raw const wfx).cast(),
                            None,
                        )
                    };
                    if hr == S_OK_HR {
                        supports_exclusive = true;
                        fmt_supported = true;
                        if probe_specs.len() < 4 && !probe_specs.contains(&spec) {
                            probe_specs.push(spec);
                        }
                        if !supported_rates.contains(&rate) {
                            supported_rates.push(rate);
                        }
                    }
                }
            }
            if fmt_supported {
                supported_formats.push(fmt);
            }
        }
    }

    // Also include mix-format fallback specs (`48 kHz I16` / `mix_spec`) in init verification so
    // rate-locked endpoints (e.g. 48kHz-only HDMI) aren't misclassified if 44.1kHz failed init.
    if supports_exclusive {
        if let Some(ms) = mix_spec {
            let mix_i16 = StreamSpec::new(ms.sample_rate, SampleFormat::I16, ms.channels);
            if !probe_specs.contains(&mix_i16) {
                probe_specs.push(mix_i16);
            }
            if !probe_specs.contains(&ms) {
                probe_specs.push(ms);
            }
        }
        let any_verified = probe_specs
            .iter()
            .any(|&spec| verify_exclusive_initializable(device, spec));
        if !any_verified {
            supports_exclusive = false;
            supported_rates.clear();
            supported_formats.clear();
        }
    }

    supported_rates.sort_unstable();

    Ok(AudioDeviceInfo {
        id,
        name,
        is_default,
        supports_exclusive,
        supports_hardware_volume,
        max_channels,
        supported_sample_rates: supported_rates,
        supported_formats,
    })
}

fn verify_exclusive_initializable(device: &IMMDevice, spec: StreamSpec) -> bool {
    let wfx = build_waveformat_extensible(spec);
    let mut def_period = 100_000i64;
    if let Ok(probe_client) = unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) } {
        let mut min_p = 0i64;
        if unsafe { probe_client.GetDevicePeriod(Some(&mut def_period), Some(&mut min_p)) }.is_ok()
        {
            def_period = def_period.max(10_000);
        } else {
            def_period = 100_000;
        }
    }

    for (flags, dur, period) in [
        (AUDCLNT_STREAMFLAGS_EVENTCALLBACK, def_period, def_period),
        (0, def_period.saturating_mul(3), 0),
    ] {
        let client_res = unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) };
        let Ok(client) = client_res else {
            continue;
        };
        let res = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                flags,
                dur,
                period,
                (&raw const wfx).cast(),
                None,
            )
        };
        match res {
            Ok(()) => return true,
            Err(err) => {
                let hr = err.code();
                if hr == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED || hr == AUDCLNT_E_DEVICE_IN_USE {
                    return true;
                }
            }
        }
    }
    false
}

impl AudioOutput for WasapiOutput {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceInfo>, EngineError> {
        run_in_mta_helper(|| unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| {
                    EngineError::ComError {
                        context: "CoCreateInstance(MMDeviceEnumerator)".to_owned(),
                        hresult: e.code().0,
                    }
                })?;

            let default_id = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .ok()
                .and_then(|d| read_device_id(&d).ok());

            let collection = enumerator
                .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
                .map_err(|e| EngineError::ComError {
                    context: "IMMDeviceEnumerator::EnumAudioEndpoints".to_owned(),
                    hresult: e.code().0,
                })?;

            let count = collection.GetCount().map_err(|e| EngineError::ComError {
                context: "IMMDeviceCollection::GetCount".to_owned(),
                hresult: e.code().0,
            })?;

            let mut out = Vec::with_capacity(count as usize);
            for idx in 0..count {
                if let Ok(dev) = collection.Item(idx) {
                    if let Ok(info) = inspect_device_info(&dev, default_id.as_deref()) {
                        out.push(info);
                    }
                }
            }
            Ok(out)
        })
    }

    fn resolve_device_id(
        &self,
        preferred_id: Option<&str>,
    ) -> Result<AudioDeviceInfo, EngineError> {
        let preferred_owned = preferred_id.map(str::to_owned);
        run_in_mta_helper(move || unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| {
                    EngineError::ComError {
                        context: "CoCreateInstance(MMDeviceEnumerator)".to_owned(),
                        hresult: e.code().0,
                    }
                })?;

            let default_id = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .ok()
                .and_then(|d| read_device_id(&d).ok());

            let device = match preferred_owned {
                Some(ref id) => {
                    let h = HSTRING::from(id.as_str());
                    enumerator
                        .GetDevice(&h)
                        .map_err(|_| EngineError::DeviceNotFound {
                            device_id: id.clone(),
                        })?
                }
                None => {
                    if let Ok(d) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) {
                        d
                    } else if let Ok(d) = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) {
                        d
                    } else {
                        let collection = enumerator
                            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
                            .map_err(|_| EngineError::DeviceNotFound {
                                device_id: "<default>".to_owned(),
                            })?;
                        collection
                            .Item(0)
                            .map_err(|_| EngineError::DeviceNotFound {
                                device_id: "<default>".to_owned(),
                            })?
                    }
                }
            };

            inspect_device_info(&device, default_id.as_deref())
        })
    }

    fn negotiate_format(
        &self,
        device_id: &str,
        requested: StreamSpec,
        source_lossless: bool,
        policy: &OutputPolicy,
    ) -> Result<NegotiatedFormat, EngineError> {
        let dev_id = device_id.to_owned();
        let policy_clone = policy.clone();

        run_in_mta_helper(move || unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| {
                    EngineError::ComError {
                        context: "CoCreateInstance(MMDeviceEnumerator)".to_owned(),
                        hresult: e.code().0,
                    }
                })?;

            let id_h = HSTRING::from(dev_id.as_str());
            let device = enumerator
                .GetDevice(&id_h)
                .map_err(|_| EngineError::DeviceNotFound {
                    device_id: dev_id.clone(),
                })?;
            let dev_name = read_device_friendly_name(&device, &dev_id);

            let supports_hardware_volume = device
                .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                .ok()
                .and_then(|vol| vol.QueryHardwareSupport().ok())
                .is_some_and(|mask| (mask & ENDPOINT_HARDWARE_SUPPORT_VOLUME) != 0);

            let client: IAudioClient =
                device
                    .Activate(CLSCTX_ALL, None)
                    .map_err(|e| EngineError::ComError {
                        context: "IMMDevice::Activate(IAudioClient)".to_owned(),
                        hresult: e.code().0,
                    })?;

            if policy_clone.mode == OutputModePreference::SharedFallback
                && policy_clone.allow_shared_fallback
            {
                return negotiate_shared_format(
                    &device,
                    &client,
                    requested,
                    supports_hardware_volume,
                    &dev_name,
                );
            }

            let backend = match policy_clone.mode {
                OutputModePreference::ExclusivePoll => OutputBackendInfo::WasapiExclusivePoll,
                _ => OutputBackendInfo::WasapiExclusiveEvent,
            };

            let candidates = ordered_exclusive_probe_candidates(requested, source_lossless);
            let mut last_err: Option<EngineError> = None;

            for (cand_spec, adaptation, reasons) in candidates {
                let wfx = build_waveformat_extensible(cand_spec);
                let hr = client.IsFormatSupported(
                    AUDCLNT_SHAREMODE_EXCLUSIVE,
                    (&raw const wfx).cast(),
                    None,
                );
                if hr == S_OK_HR {
                    return Ok(NegotiatedFormat {
                        requested_spec: requested,
                        output_spec: cand_spec,
                        backend,
                        adaptation,
                        supports_hardware_volume,
                        non_bitperfect_reasons: reasons,
                    });
                }
                let mapped =
                    map_hresult(hr, "IAudioClient::IsFormatSupported", &dev_name, cand_spec);
                if matches!(
                    mapped,
                    EngineError::DeviceInUse
                        | EngineError::ExclusiveModeNotAllowed
                        | EngineError::DeviceInvalidated
                ) {
                    if policy_clone.allow_shared_fallback
                        && !matches!(mapped, EngineError::DeviceInvalidated)
                        && let Ok(shared) = negotiate_shared_format(
                            &device,
                            &client,
                            requested,
                            supports_hardware_volume,
                            &dev_name,
                        )
                    {
                        return Ok(shared);
                    }
                    return Err(mapped);
                }
                last_err = Some(mapped);
            }

            if policy_clone.allow_shared_fallback {
                if let Ok(shared) = negotiate_shared_format(
                    &device,
                    &client,
                    requested,
                    supports_hardware_volume,
                    &dev_name,
                ) {
                    return Ok(shared);
                }
            }

            Err(last_err.unwrap_or(EngineError::UnsupportedHardwareFormat {
                device: dev_name,
                requested,
            }))
        })
    }

    fn open_session(
        &mut self,
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        WasapiSession::spawn(config, channels, telemetry, events_tx)
    }
}

fn verify_shared_initializable(device: &IMMDevice, spec: StreamSpec) -> bool {
    let wfx = build_waveformat_extensible(spec);
    let Ok(client) = (unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }) else {
        return false;
    };
    let res = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            200_000,
            0,
            (&raw const wfx).cast(),
            None,
        )
    };
    res.is_ok()
}

unsafe fn negotiate_shared_format(
    device: &IMMDevice,
    client: &IAudioClient,
    requested: StreamSpec,
    supports_hardware_volume: bool,
    dev_name: &str,
) -> Result<NegotiatedFormat, EngineError> {
    let mix_ptr = unsafe { client.GetMixFormat() }.map_err(|e| EngineError::ComError {
        context: "IAudioClient::GetMixFormat".to_owned(),
        hresult: e.code().0,
    })?;
    let mix_spec = parse_mix_format_ptr(mix_ptr);
    if !mix_ptr.is_null() {
        unsafe { CoTaskMemFree(Some(mix_ptr.cast())) };
    }

    let mix = mix_spec.unwrap_or_else(|| StreamSpec::new(48_000, SampleFormat::F32, 2));
    let mut chosen = mix;

    if !requested.sample_format.is_dsd() {
        let out_fmt = match requested.sample_format {
            SampleFormat::I24P => SampleFormat::I24In32,
            other => other,
        };
        let mut candidates = Vec::new();
        // Prefer exact source channel count when supported cleanly via Windows AUTOCONVERTPCM.
        if requested.channels == mix.channels {
            candidates.push(StreamSpec::with_valid_bits(
                requested.sample_rate,
                out_fmt,
                requested.valid_bits_per_sample,
                requested.channels,
                requested.channel_mask,
            ));
            candidates.push(StreamSpec::with_valid_bits(
                requested.sample_rate,
                mix.sample_format,
                mix.valid_bits_per_sample,
                mix.channels,
                mix.channel_mask,
            ));
        }
        // Always include the endpoint's exact Windows Shared mix format as the guaranteed fallback.
        candidates.push(mix);

        for cand in candidates {
            if cand == mix || verify_shared_initializable(device, cand) {
                chosen = cand;
                break;
            }
        }
    }

    if chosen != mix && !verify_shared_initializable(device, chosen) {
        chosen = mix;
    }

    // Double check even `mix` opens cleanly; otherwise report structured format failure.
    if !verify_shared_initializable(device, chosen) {
        return Err(EngineError::UnsupportedHardwareFormat {
            device: dev_name.to_owned(),
            requested,
        });
    }

    let mut reasons =
        vec!["Opt-in WASAPI Shared mode passes through Windows audio mixer".to_owned()];
    if requested.sample_format.is_dsd() {
        reasons.push("DSD stream decimated to PCM for Shared/non-DoP endpoint".to_owned());
    }
    if chosen.channels != requested.channels {
        reasons.push(format!(
            "Channel layout adapted ({} ch -> {} ch)",
            requested.channels, chosen.channels
        ));
    }
    if chosen.sample_rate != requested.sample_rate {
        reasons.push(format!(
            "Sample rate converted ({} Hz -> {} Hz)",
            requested.sample_rate, chosen.sample_rate
        ));
    }

    Ok(NegotiatedFormat {
        requested_spec: requested,
        output_spec: chosen,
        backend: OutputBackendInfo::WasapiShared,
        adaptation: FormatAdaptation::LossyToPcm,
        supports_hardware_volume,
        non_bitperfect_reasons: reasons,
    })
}
