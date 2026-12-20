//! Dedicated COM MTA + MMCSS "Pro Audio" WASAPI Render Thread and zero-alloc render loop.

use std::ptr::slice_from_raw_parts_mut;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    DEVICE_STATE_ACTIVE, IAudioClient, IAudioClock, IAudioRenderClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE,
    SetEvent, SetWaitableTimer, WaitForMultipleObjects,
};
use windows::core::HSTRING;

use crate::core::{EngineError, OutputBackendInfo, VolumeMode};
use crate::output::traits::{OutputSession, RenderCommand, RenderEvent, SessionConfig};
use crate::output::wasapi::backend::{
    DevicePeriods, WasapiClientOps, initialize_with_alignment_recovery,
};
use crate::output::wasapi::format::{build_waveformat_extensible, map_win_err};
use crate::pipeline::block::{AudioBlock, BlockFlags, RenderChannels, StreamPositionMap};
use crate::pipeline::telemetry::AtomicTelemetry;

const TIMER_ALL_ACCESS_MASK: u32 = 0x001F_0003;

/// RAII COM apartment guard ensuring `CoUninitialize` runs on the same thread after all COM
/// objects have dropped.
pub struct ComApartmentGuard {
    should_uninit: bool,
}

impl ComApartmentGuard {
    /// Initialize COM in Multi-Threaded Apartment (`COINIT_MULTITHREADED`).
    pub fn mta() -> Result<Self, EngineError> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else {
            Err(EngineError::ComError {
                context: "CoInitializeEx(MTA)".to_owned(),
                hresult: hr.0,
            })
        }
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

/// RAII guard for Windows MMCSS `"Pro Audio"` real-time thread priority.
struct MmcssGuard {
    handle: HANDLE,
}

impl MmcssGuard {
    fn new(task_name: &str) -> Option<Self> {
        let mut task_index = 0u32;
        let name = HSTRING::from(task_name);
        let handle = unsafe { AvSetMmThreadCharacteristicsW(&name, &mut task_index) }.ok()?;
        Some(Self { handle })
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            let _ = unsafe { AvRevertMmThreadCharacteristics(self.handle) };
        }
    }
}

/// Thread-safe handle wrapper around a Win32 manual/auto-reset Event `HANDLE`.
struct EventHandle {
    raw: isize,
}

impl EventHandle {
    fn create() -> Result<Self, EngineError> {
        let handle = unsafe { CreateEventW(None, false, false, None) }.map_err(|e| {
            EngineError::WindowsError {
                context: "CreateEventW".to_owned(),
                code: e.code().0,
            }
        })?;
        Ok(Self {
            raw: handle.0 as isize,
        })
    }

    fn as_handle(&self) -> HANDLE {
        HANDLE(self.raw as *mut core::ffi::c_void)
    }

    fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.as_handle());
        }
    }
}

impl Drop for EventHandle {
    fn drop(&mut self) {
        let h = self.as_handle();
        if !h.is_invalid() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

struct TimerHandle {
    raw: isize,
}

impl TimerHandle {
    fn create_high_res() -> Result<Self, EngineError> {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS_MASK,
            )
        }
        .map_err(|e| EngineError::WindowsError {
            context: "CreateWaitableTimerExW".to_owned(),
            code: e.code().0,
        })?;
        Ok(Self {
            raw: handle.0 as isize,
        })
    }

    fn as_handle(&self) -> HANDLE {
        HANDLE(self.raw as *mut core::ffi::c_void)
    }

    fn arm_once_hns(&self, hns: i64) {
        let due_time = -hns.max(5_000);
        unsafe {
            let _ = SetWaitableTimer(self.as_handle(), &due_time, 0, None, None, false);
        }
    }
}

impl Drop for TimerHandle {
    fn drop(&mut self) {
        let h = self.as_handle();
        if !h.is_invalid() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

/// Real Windows COM WASAPI client bound strictly to the Render Thread's MTA scope.
pub struct ComWasapiClient {
    device_id: String,
    device_name: String,
    spec: crate::core::StreamSpec,
    client: Option<IAudioClient>,
    render_client: Option<IAudioRenderClient>,
    audio_clock: Option<IAudioClock>,
    endpoint_volume: Option<IAudioEndpointVolume>,
}

impl ComWasapiClient {
    /// Activate `IAudioClient` (and optional `IAudioEndpointVolume`) on the current MTA thread.
    pub fn activate(
        device_id: String,
        device_name: String,
        spec: crate::core::StreamSpec,
        enable_hw_volume: bool,
    ) -> Result<Self, EngineError> {
        let (client, endpoint_volume) = activate_com_interfaces(&device_id, enable_hw_volume)?;
        Ok(Self {
            device_id,
            device_name,
            spec,
            client: Some(client),
            render_client: None,
            audio_clock: None,
            endpoint_volume,
        })
    }

    fn client_ref(&self) -> Result<&IAudioClient, EngineError> {
        self.client
            .as_ref()
            .ok_or_else(|| EngineError::InvalidState {
                message: "IAudioClient not active".to_owned(),
            })
    }
}

fn activate_com_interfaces(
    device_id: &str,
    enable_hw_volume: bool,
) -> Result<(IAudioClient, Option<IAudioEndpointVolume>), EngineError> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| {
                EngineError::ComError {
                    context: "CoCreateInstance(MMDeviceEnumerator)".to_owned(),
                    hresult: e.code().0,
                }
            })?;

        let id_h = HSTRING::from(device_id);
        let device = enumerator
            .GetDevice(&id_h)
            .map_err(|_| EngineError::DeviceNotFound {
                device_id: device_id.to_owned(),
            })?;

        let state = device.GetState().unwrap_or(DEVICE_STATE_ACTIVE);
        if state != DEVICE_STATE_ACTIVE {
            return Err(EngineError::DeviceNotFound {
                device_id: device_id.to_owned(),
            });
        }

        let _ = (eRender, INFINITE);

        let client: IAudioClient =
            device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| EngineError::ComError {
                    context: "IMMDevice::Activate(IAudioClient)".to_owned(),
                    hresult: e.code().0,
                })?;

        let endpoint_volume = if enable_hw_volume {
            device
                .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                .ok()
        } else {
            None
        };

        Ok((client, endpoint_volume))
    }
}

impl WasapiClientOps for ComWasapiClient {
    fn get_device_period(&self) -> Result<DevicePeriods, EngineError> {
        let client = self.client_ref()?;
        let mut default_period = 0i64;
        let mut min_period = 0i64;
        unsafe { client.GetDevicePeriod(Some(&mut default_period), Some(&mut min_period)) }
            .map_err(|e| {
                map_win_err(
                    &e,
                    "IAudioClient::GetDevicePeriod",
                    &self.device_name,
                    self.spec,
                )
            })?;
        Ok(DevicePeriods {
            default_period_hns: default_period,
            min_period_hns: min_period,
        })
    }

    fn initialize_stream(
        &mut self,
        backend: OutputBackendInfo,
        spec: crate::core::StreamSpec,
        buffer_duration_hns: i64,
        periodicity_hns: i64,
    ) -> Result<(), EngineError> {
        let wfx = build_waveformat_extensible(spec);
        let (share_mode, stream_flags) = match backend {
            OutputBackendInfo::WasapiExclusiveEvent => (
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            ),
            OutputBackendInfo::WasapiExclusivePoll => (AUDCLNT_SHAREMODE_EXCLUSIVE, 0),
            OutputBackendInfo::WasapiShared => {
                // Opt-in Shared mode lets Windows SRC handle mismatched OS mixer rate when needed.
                (
                    AUDCLNT_SHAREMODE_SHARED,
                    windows::Win32::Media::Audio::AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | windows::Win32::Media::Audio::AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                )
            }
            _ => (
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            ),
        };

        let client = self.client_ref()?;
        unsafe {
            client.Initialize(
                share_mode,
                stream_flags,
                buffer_duration_hns,
                periodicity_hns,
                (&raw const wfx).cast(),
                None,
            )
        }
        .map_err(|e| map_win_err(&e, "IAudioClient::Initialize", &self.device_name, spec))?;

        let render_client: IAudioRenderClient = unsafe { client.GetService() }.map_err(|e| {
            map_win_err(
                &e,
                "IAudioClient::GetService(IAudioRenderClient)",
                &self.device_name,
                spec,
            )
        })?;
        let audio_clock: IAudioClock = unsafe { client.GetService() }.map_err(|e| {
            map_win_err(
                &e,
                "IAudioClient::GetService(IAudioClock)",
                &self.device_name,
                spec,
            )
        })?;

        self.spec = spec;
        self.render_client = Some(render_client);
        self.audio_clock = Some(audio_clock);
        Ok(())
    }

    fn recreate_client(&mut self) -> Result<(), EngineError> {
        // Drop old COM interfaces strictly on the Render Thread before re-activating.
        self.render_client = None;
        self.audio_clock = None;
        let enable_hw_vol = self.endpoint_volume.is_some();
        self.endpoint_volume = None;
        self.client = None;

        let (client, endpoint_volume) = activate_com_interfaces(&self.device_id, enable_hw_vol)?;
        self.client = Some(client);
        self.endpoint_volume = endpoint_volume;
        Ok(())
    }

    fn get_buffer_size(&self) -> Result<u32, EngineError> {
        let client = self.client_ref()?;
        unsafe { client.GetBufferSize() }.map_err(|e| {
            map_win_err(
                &e,
                "IAudioClient::GetBufferSize",
                &self.device_name,
                self.spec,
            )
        })
    }

    fn get_current_padding(&self) -> Result<u32, EngineError> {
        let client = self.client_ref()?;
        unsafe { client.GetCurrentPadding() }.map_err(|e| {
            map_win_err(
                &e,
                "IAudioClient::GetCurrentPadding",
                &self.device_name,
                self.spec,
            )
        })
    }

    fn set_event_handle(&self, event_handle_raw: isize) -> Result<(), EngineError> {
        let client = self.client_ref()?;
        let handle = HANDLE(event_handle_raw as *mut core::ffi::c_void);
        unsafe { client.SetEventHandle(handle) }.map_err(|e| {
            map_win_err(
                &e,
                "IAudioClient::SetEventHandle",
                &self.device_name,
                self.spec,
            )
        })
    }

    fn start(&self) -> Result<(), EngineError> {
        let client = self.client_ref()?;
        unsafe { client.Start() }
            .map_err(|e| map_win_err(&e, "IAudioClient::Start", &self.device_name, self.spec))
    }

    fn stop(&self) -> Result<(), EngineError> {
        let client = self.client_ref()?;
        unsafe { client.Stop() }
            .map_err(|e| map_win_err(&e, "IAudioClient::Stop", &self.device_name, self.spec))
    }

    fn write_buffer<F>(&self, frames: u32, block_align: usize, fill: F) -> Result<(), EngineError>
    where
        F: FnOnce(&mut [u8]),
    {
        if frames == 0 {
            return Ok(());
        }
        let Some(rc) = &self.render_client else {
            return Err(EngineError::InvalidState {
                message: "IAudioRenderClient not initialized".to_owned(),
            });
        };
        let byte_len = frames as usize * block_align;
        let ptr = unsafe { rc.GetBuffer(frames) }.map_err(|e| {
            map_win_err(
                &e,
                "IAudioRenderClient::GetBuffer",
                &self.device_name,
                self.spec,
            )
        })?;
        // SAFETY: WASAPI guarantees `ptr` points to `frames * nBlockAlign` writable bytes until ReleaseBuffer.
        let slice = unsafe { &mut *slice_from_raw_parts_mut(ptr, byte_len) };
        fill(slice);
        unsafe { rc.ReleaseBuffer(frames, 0) }.map_err(|e| {
            map_win_err(
                &e,
                "IAudioRenderClient::ReleaseBuffer",
                &self.device_name,
                self.spec,
            )
        })
    }

    fn get_clock_frequency(&self) -> Result<u64, EngineError> {
        let Some(clock) = &self.audio_clock else {
            return Ok(u64::from(self.spec.sample_rate.max(1)));
        };
        unsafe { clock.GetFrequency() }.map_err(|e| {
            map_win_err(
                &e,
                "IAudioClock::GetFrequency",
                &self.device_name,
                self.spec,
            )
        })
    }

    fn get_clock_position(&self) -> Result<u64, EngineError> {
        let Some(clock) = &self.audio_clock else {
            return Ok(0);
        };
        let mut pos = 0u64;
        unsafe { clock.GetPosition(&mut pos, None) }.map_err(|e| {
            map_win_err(&e, "IAudioClock::GetPosition", &self.device_name, self.spec)
        })?;
        Ok(pos)
    }

    fn set_hardware_volume_db(&self, db: f32) -> Result<(), EngineError> {
        if let Some(vol) = &self.endpoint_volume {
            unsafe { vol.SetMasterVolumeLevel(db, core::ptr::null()) }.map_err(|e| {
                map_win_err(
                    &e,
                    "IAudioEndpointVolume::SetMasterVolumeLevel",
                    &self.device_name,
                    self.spec,
                )
            })
        } else {
            Ok(())
        }
    }
}

/// Active WASAPI Render Thread session handle held by the Control Thread.
pub struct WasapiSession {
    cmd_tx: Sender<RenderCommand>,
    stop_event: Arc<EventHandle>,
    hardware_frames: u32,
    join_handle: Option<JoinHandle<RenderChannels>>,
}

impl WasapiSession {
    /// Spawn the dedicated `COM MTA` + `MMCSS Pro Audio` WASAPI Render Thread, perform format
    /// initialization, alignment retry, pre-fill, and `Start()`, returning once ready (or
    /// returning `RenderChannels` intact on failure).
    pub fn spawn(
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        let stop_event = match EventHandle::create() {
            Ok(ev) => Arc::new(ev),
            Err(err) => return Err((err, channels)),
        };
        let stop_event_worker = Arc::clone(&stop_event);

        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (init_tx, init_rx) = crossbeam_channel::bounded::<Result<u32, EngineError>>(1);
        let channels_slot = Arc::new(std::sync::Mutex::new(Some(channels)));
        let channels_worker = Arc::clone(&channels_slot);

        let join_handle = match thread::Builder::new()
            .name("bp-wasapi-render".to_owned())
            .spawn(move || {
                let channels = channels_worker
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .unwrap_or_else(empty_render_channels);
                let _com_guard = match ComApartmentGuard::mta() {
                    Ok(g) => g,
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                        return channels;
                    }
                };
                let _mmcss_guard = MmcssGuard::new("Pro Audio");

                let hw_enable_vol = matches!(config.volume_mode, VolumeMode::HardwareEndpointDb(_))
                    || (config.negotiated.adaptation == crate::core::FormatAdaptation::DoP24
                        && config.negotiated.supports_hardware_volume);
                let client = match ComWasapiClient::activate(
                    config.device_id.clone(),
                    config.device_name.clone(),
                    config.negotiated.output_spec,
                    hw_enable_vol,
                ) {
                    Ok(c) => c,
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                        return channels;
                    }
                };

                run_wasapi_session_thread(
                    client,
                    config,
                    channels,
                    telemetry,
                    events_tx,
                    cmd_rx,
                    stop_event_worker,
                    init_tx,
                )
            }) {
            Ok(h) => h,
            Err(io_err) => {
                let recovered = channels_slot
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .unwrap_or_else(empty_render_channels);
                return Err((
                    EngineError::Io {
                        path: None,
                        source: io_err,
                    },
                    recovered,
                ));
            }
        };

        match init_rx.recv() {
            Ok(Ok(hardware_frames)) => Ok(Box::new(Self {
                cmd_tx,
                stop_event,
                hardware_frames,
                join_handle: Some(join_handle),
            })),
            Ok(Err(err)) => {
                let recovered = join_handle
                    .join()
                    .unwrap_or_else(|_| empty_render_channels());
                Err((err, recovered))
            }
            Err(_) => {
                let recovered = join_handle
                    .join()
                    .unwrap_or_else(|_| empty_render_channels());
                Err((EngineError::ChannelClosed, recovered))
            }
        }
    }
}

impl OutputSession for WasapiSession {
    fn hardware_buffer_frames(&self) -> u32 {
        self.hardware_frames
    }

    fn signal_stop(&self) {
        self.stop_event.signal();
    }

    fn pause_locked(&mut self) -> Result<(u64, u64), EngineError> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.cmd_tx
            .send(RenderCommand::PauseLocked { reply: reply_tx })
            .map_err(|_| EngineError::ChannelClosed)?;
        self.stop_event.signal();
        reply_rx.recv().map_err(|_| EngineError::ChannelClosed)?
    }

    fn resume_locked(&mut self) -> Result<(), EngineError> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.cmd_tx
            .send(RenderCommand::ResumeLocked { reply: reply_tx })
            .map_err(|_| EngineError::ChannelClosed)?;
        self.stop_event.signal();
        reply_rx.recv().map_err(|_| EngineError::ChannelClosed)?
    }

    fn flush_stale_blocks(&mut self, min_gen: u64) -> Result<(), EngineError> {
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.cmd_tx
            .send(RenderCommand::FlushStaleBlocks {
                min_gen,
                reply: reply_tx,
            })
            .map_err(|_| EngineError::ChannelClosed)?;
        self.stop_event.signal();
        reply_rx.recv().map_err(|_| EngineError::ChannelClosed)
    }

    fn set_hardware_volume_db(&mut self, db: f32) -> Result<(), EngineError> {
        if self.hardware_frames == 0 {
            return Ok(());
        }
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        self.cmd_tx
            .send(RenderCommand::SetHardwareVolumeDb {
                db,
                reply: reply_tx,
            })
            .map_err(|_| EngineError::ChannelClosed)?;
        self.stop_event.signal();
        reply_rx.recv().map_err(|_| EngineError::ChannelClosed)?
    }

    fn close_and_join(mut self: Box<Self>) -> Result<RenderChannels, EngineError> {
        let _ = self.cmd_tx.send(RenderCommand::Shutdown);
        self.stop_event.signal();
        if let Some(h) = self.join_handle.take() {
            match h.join() {
                Ok(channels) => Ok(channels),
                Err(_) => Err(EngineError::ChannelClosed),
            }
        } else {
            Err(EngineError::ChannelClosed)
        }
    }
}

fn empty_render_channels() -> RenderChannels {
    let (free_tx, _) = rtrb::RingBuffer::new(0);
    let (_, ready_rx) = rtrb::RingBuffer::new(0);
    RenderChannels { ready_rx, free_tx }
}

/// Core WASAPI session driver shared across production COM and Level 3 fault-injection tests.
#[allow(clippy::too_many_arguments)]
fn run_wasapi_session_thread<C: WasapiClientOps>(
    mut client: C,
    config: SessionConfig,
    mut channels: RenderChannels,
    telemetry: Arc<AtomicTelemetry>,
    events_tx: Sender<RenderEvent>,
    cmd_rx: Receiver<RenderCommand>,
    stop_event: Arc<EventHandle>,
    init_tx: Sender<Result<u32, EngineError>>,
) -> RenderChannels {
    let backend = config.negotiated.backend;
    let spec = config.negotiated.output_spec;

    let (buffer_frame_count, period_hns) =
        match initialize_with_alignment_recovery(&mut client, backend, spec, config.latency_tier) {
            Ok(v) => v,
            Err(err) => {
                let _ = init_tx.send(Err(err));
                return channels;
            }
        };

    let wasapi_event = if backend == OutputBackendInfo::WasapiExclusiveEvent {
        match EventHandle::create() {
            Ok(ev) => {
                if let Err(err) = client.set_event_handle(ev.raw) {
                    let _ = init_tx.send(Err(err));
                    return channels;
                }
                Some(ev)
            }
            Err(err) => {
                let _ = init_tx.send(Err(err));
                return channels;
            }
        }
    } else {
        None
    };

    let poll_timer = if backend != OutputBackendInfo::WasapiExclusiveEvent {
        match TimerHandle::create_high_res() {
            Ok(t) => Some(t),
            Err(err) => {
                let _ = init_tx.send(Err(err));
                return channels;
            }
        }
    } else {
        None
    };

    let clock_freq = match client.get_clock_frequency() {
        Ok(f) => f.max(1),
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return channels;
        }
    };

    match config.volume_mode {
        VolumeMode::HardwareEndpointDb(db) => {
            if let Err(err) = client.set_hardware_volume_db(db) {
                let _ = init_tx.send(Err(err));
                return channels;
            }
        }
        VolumeMode::LockedUnity => {
            if config.negotiated.adaptation == crate::core::FormatAdaptation::DoP24
                && config.negotiated.supports_hardware_volume
            {
                let _ = client.set_hardware_volume_db(0.0);
            }
        }
    }

    let mut state = RenderLoopState::new(
        spec,
        backend,
        buffer_frame_count,
        clock_freq,
        config.clock_lock_silence_ms,
        config.generation,
        config.initial_track_id,
        config.initial_track_start_frame,
    );

    // MANDATORY PRE-FILL BEFORE Start(): prevents event-handle deadlock on UAC2 and Realtek drivers.
    let block_align = spec.block_align().max(1);
    if let Err(err) = client.write_buffer(buffer_frame_count, block_align, |dst| {
        dst.fill(0);
    }) {
        let _ = init_tx.send(Err(err));
        return channels;
    }
    state.account_prefill_zeros(buffer_frame_count);

    if let Err(err) = client.start() {
        let _ = init_tx.send(Err(err));
        return channels;
    }

    let _ = init_tx.send(Ok(buffer_frame_count));

    // Steady-state zero-allocation render loop.
    loop {
        if state.paused_locked {
            let handles = [stop_event.as_handle()];
            unsafe {
                let _ = WaitForMultipleObjects(&handles, false, 2000);
            }
        } else if let Some(ev) = &wasapi_event {
            let handles = [ev.as_handle(), stop_event.as_handle()];
            let res = unsafe { WaitForMultipleObjects(&handles, false, 2000) };
            let wake_idx = res.0.wrapping_sub(WAIT_OBJECT_0.0);
            if wake_idx == 0 {
                if let Err(err) =
                    render_one_period(&client, &mut state, &mut channels, &telemetry, &events_tx)
                {
                    handle_render_loop_err(err, &events_tx);
                    break;
                }
            }
        } else if let Some(timer) = &poll_timer {
            timer.arm_once_hns((period_hns / 2).max(5_000));
            let handles = [timer.as_handle(), stop_event.as_handle()];
            let res = unsafe { WaitForMultipleObjects(&handles, false, 2000) };
            let wake_idx = res.0.wrapping_sub(WAIT_OBJECT_0.0);
            if wake_idx == 0 {
                if let Err(err) =
                    render_one_period(&client, &mut state, &mut channels, &telemetry, &events_tx)
                {
                    handle_render_loop_err(err, &events_tx);
                    break;
                }
            }
        }

        // Process any queued Control -> Render commands synchronously on this COM MTA thread.
        let mut should_exit = false;
        loop {
            match cmd_rx.try_recv() {
                Ok(RenderCommand::PauseLocked { reply }) => {
                    let res = client.stop().map(|()| {
                        state.paused_locked = true;
                        telemetry.rt_clear_peaks();
                        let clock_pos = client.get_clock_position().unwrap_or(0);
                        let dac_stream_frames = stream_frames_from_clock(
                            clock_pos,
                            state.sample_rate,
                            state.clock_freq,
                        );
                        state.pos_map.resolve(dac_stream_frames).map_or(
                            (state.last_track_id, state.last_track_frame),
                            |(t, f, _, _)| (t, f),
                        )
                    });
                    let _ = reply.send(res);
                }
                Ok(RenderCommand::ResumeLocked { reply }) => {
                    let res = client.start().map(|()| {
                        state.paused_locked = false;
                    });
                    let _ = reply.send(res);
                }
                Ok(RenderCommand::FlushStaleBlocks { min_gen, reply }) => {
                    state.flush_stale_to_free(min_gen, &mut channels);
                    let _ = reply.send(());
                }
                Ok(RenderCommand::SetHardwareVolumeDb { db, reply }) => {
                    let _ = reply.send(client.set_hardware_volume_db(db));
                }
                Ok(RenderCommand::Shutdown) => {
                    should_exit = true;
                    break;
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }

        if should_exit {
            let _ = client.stop();
            break;
        }
    }

    if let Some(mut blk) = state.current_block.take() {
        blk.reset_for_pool();
        let _ = channels.free_tx.push(blk);
    }
    // `client` drops inside this Render Thread before `ComApartmentGuard` calls `CoUninitialize`.
    drop(client);
    channels
}

fn handle_render_loop_err(err: EngineError, events_tx: &Sender<RenderEvent>) {
    match err {
        EngineError::DeviceInvalidated => {
            let _ = events_tx.send(RenderEvent::DeviceLost { error: err });
        }
        other => {
            let _ = events_tx.send(RenderEvent::SessionError { error: other });
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct DrainTarget {
    final_stream_frame: u64,
    generation: u64,
    track_id: u64,
    format_change_next: bool,
    queue_ended: bool,
    frames_written_since_eof: u64,
}

/// Pure zero-allocation render state shared by WASAPI and Level 2/3 RT tests.
pub struct RenderLoopState {
    pub sample_rate: u32,
    pub block_align: usize,
    pub backend: OutputBackendInfo,
    pub buffer_frame_count: u32,
    pub clock_freq: u64,
    pub active_gen: u64,
    pub paused_locked: bool,
    pub remaining_clock_lock_silence_frames: u64,
    pub stream_frames_written: u64,
    pub current_block: Option<AudioBlock>,
    pub current_block_frame_cursor: usize,
    pub pos_map: StreamPositionMap,
    pub last_track_id: u64,
    pub last_track_frame: u64,
    drain_target: Option<DrainTarget>,
    idle_after_drain: bool,
}

impl RenderLoopState {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        spec: crate::core::StreamSpec,
        backend: OutputBackendInfo,
        buffer_frame_count: u32,
        clock_freq: u64,
        clock_lock_silence_ms: u32,
        initial_gen: u64,
        initial_track_id: u64,
        initial_track_start_frame: u64,
    ) -> Self {
        let clamped_ms = u64::from(clock_lock_silence_ms.min(300));
        let silence_frames = (clamped_ms * u64::from(spec.sample_rate)) / 1_000;
        Self {
            sample_rate: spec.sample_rate.max(1),
            block_align: spec.block_align().max(1),
            backend,
            buffer_frame_count,
            clock_freq: clock_freq.max(1),
            active_gen: initial_gen,
            paused_locked: false,
            remaining_clock_lock_silence_frames: silence_frames,
            stream_frames_written: 0,
            current_block: None,
            current_block_frame_cursor: 0,
            pos_map: StreamPositionMap::new(),
            last_track_id: initial_track_id,
            last_track_frame: initial_track_start_frame,
            drain_target: None,
            idle_after_drain: false,
        }
    }

    pub fn is_draining_or_idle(&self) -> bool {
        self.drain_target.is_some() || self.idle_after_drain
    }

    pub fn account_prefill_zeros(&mut self, prefill_frames: u32) {
        let f = u64::from(prefill_frames);
        self.stream_frames_written = self.stream_frames_written.saturating_add(f);
        self.remaining_clock_lock_silence_frames =
            self.remaining_clock_lock_silence_frames.saturating_sub(f);
    }

    /// Recycle stale blocks (`generation < min_gen`) while preserving pool conservation.
    pub fn flush_stale_to_free(&mut self, min_gen: u64, channels: &mut RenderChannels) {
        self.active_gen = min_gen;
        self.drain_target = None;
        self.idle_after_drain = false;
        if let Some(mut blk) = self.current_block.take() {
            if blk.generation < min_gen {
                blk.reset_for_pool();
                let _ = channels.free_tx.push(blk);
                self.current_block_frame_cursor = 0;
            } else {
                self.current_block = Some(blk);
            }
        }
        while let Ok(mut blk) = channels.ready_rx.pop() {
            blk.reset_for_pool();
            let _ = channels.free_tx.push(blk);
        }
    }

    /// Fill exactly `frames` interleaved audio frames into `dst` with ZERO heap allocations.
    pub fn fill_period_zero_alloc(
        &mut self,
        frames: u32,
        dst: &mut [u8],
        channels: &mut RenderChannels,
        telemetry: &AtomicTelemetry,
    ) {
        let total_frames = frames as usize;
        let needed_bytes = total_frames * self.block_align;
        let mut frame_cursor = 0usize;

        if self.remaining_clock_lock_silence_frames > 0 {
            let take = (self.remaining_clock_lock_silence_frames as usize).min(total_frames);
            let bytes = take * self.block_align;
            dst[..bytes].fill(0);
            self.remaining_clock_lock_silence_frames -= take as u64;
            self.stream_frames_written += take as u64;
            frame_cursor += take;
        }

        if self.drain_target.is_some() || self.idle_after_drain {
            if frame_cursor < total_frames {
                let start_b = frame_cursor * self.block_align;
                dst[start_b..needed_bytes].fill(0);
                let zero_frames = (total_frames - frame_cursor) as u64;
                self.stream_frames_written += zero_frames;
                if let Some(dt) = &mut self.drain_target {
                    dt.frames_written_since_eof += zero_frames;
                }
            }
            return;
        }

        while frame_cursor < total_frames {
            if self.current_block.is_none() {
                match channels.ready_rx.pop() {
                    Ok(mut blk) => {
                        if blk.generation < self.active_gen {
                            blk.reset_for_pool();
                            let _ = channels.free_tx.push(blk);
                            continue;
                        }
                        self.current_block_frame_cursor = 0;
                        self.current_block = Some(blk);
                    }
                    Err(_) => {
                        // Xrun: fill missing tail with digital silence and increment atomic xrun counter.
                        let start_b = frame_cursor * self.block_align;
                        dst[start_b..needed_bytes].fill(0);
                        self.stream_frames_written += (total_frames - frame_cursor) as u64;
                        telemetry.rt_inc_xrun();
                        break;
                    }
                }
            }

            let Some(mut blk) = self.current_block.take() else {
                continue;
            };

            let blk_avail_frames = blk
                .frame_count
                .saturating_sub(self.current_block_frame_cursor);
            let want_frames = total_frames - frame_cursor;
            let copy_frames = blk_avail_frames.min(want_frames);

            if copy_frames > 0 {
                let src_start = self.current_block_frame_cursor * self.block_align;
                let src_end = src_start + copy_frames * self.block_align;
                let dst_start = frame_cursor * self.block_align;
                let dst_end = dst_start + copy_frames * self.block_align;
                dst[dst_start..dst_end].copy_from_slice(&blk.data[src_start..src_end]);

                let blk_frames = blk.frame_count.max(1) as u64;
                let blk_src_frames = if blk.source_frame_count > 0 {
                    blk.source_frame_count as u64
                } else {
                    blk_frames
                };
                let (track_off_start, track_slice_len) = if blk_src_frames == blk_frames {
                    (self.current_block_frame_cursor as u64, copy_frames as u64)
                } else {
                    let s0 = ((self.current_block_frame_cursor as u128 * blk_src_frames as u128)
                        / blk_frames as u128) as u64;
                    let s1 = (((self.current_block_frame_cursor + copy_frames) as u128
                        * blk_src_frames as u128)
                        / blk_frames as u128) as u64;
                    (s0, s1.saturating_sub(s0).max(1))
                };

                self.pos_map.record_audio_span(
                    self.stream_frames_written,
                    copy_frames as u64,
                    blk.track_id,
                    blk.start_frame + track_off_start,
                    track_slice_len,
                    blk.peak_l_bits,
                    blk.peak_r_bits,
                );

                self.stream_frames_written += copy_frames as u64;
                self.current_block_frame_cursor += copy_frames;
                frame_cursor += copy_frames;
            }

            if self.current_block_frame_cursor >= blk.frame_count {
                let flags = blk.flags;
                let blk_gen = blk.generation;
                let blk_track = blk.track_id;
                blk.reset_for_pool();
                let _ = channels.free_tx.push(blk);
                self.current_block_frame_cursor = 0;

                if flags.contains(BlockFlags::END_OF_TRACK)
                    && flags.intersects(BlockFlags::FORMAT_CHANGE_NEXT | BlockFlags::END_OF_QUEUE)
                {
                    let rem = total_frames - frame_cursor;
                    if rem > 0 {
                        let start_b = frame_cursor * self.block_align;
                        dst[start_b..needed_bytes].fill(0);
                    }
                    self.drain_target = Some(DrainTarget {
                        final_stream_frame: self.stream_frames_written,
                        generation: blk_gen,
                        track_id: blk_track,
                        format_change_next: flags.contains(BlockFlags::FORMAT_CHANGE_NEXT),
                        queue_ended: flags.contains(BlockFlags::END_OF_QUEUE),
                        frames_written_since_eof: rem as u64,
                    });
                    self.stream_frames_written += rem as u64;
                    break;
                }
            } else {
                self.current_block = Some(blk);
            }
        }
    }

    /// Update atomic progress from hardware `IAudioClock` position and fire `DrainComplete`
    /// only after the DAC finishes clocking out the final audible frame.
    pub fn publish_clock_and_check_drain(
        &mut self,
        clock_pos: u64,
        telemetry: &AtomicTelemetry,
        events_tx: &Sender<RenderEvent>,
    ) {
        let dac_stream_frames =
            stream_frames_from_clock(clock_pos, self.sample_rate, self.clock_freq);

        if let Some((track_id, track_frame, peak_l, peak_r)) =
            self.pos_map.resolve(dac_stream_frames)
        {
            self.last_track_id = track_id;
            self.last_track_frame = track_frame;
            telemetry.rt_publish_progress(track_id, track_frame, peak_l, peak_r);
        }

        if let Some(dt) = self.drain_target {
            let safety_limit = u64::from(self.buffer_frame_count)
                .saturating_mul(3)
                .max(2_048);
            if dac_stream_frames >= dt.final_stream_frame
                || dt.frames_written_since_eof >= safety_limit
            {
                self.drain_target = None;
                self.idle_after_drain = true;
                telemetry.rt_clear_peaks();
                let _ = events_tx.send(RenderEvent::DrainComplete {
                    generation: dt.generation,
                    ended_track_id: dt.track_id,
                    format_change_next: dt.format_change_next,
                    queue_ended: dt.queue_ended,
                });
            }
        }
    }
}

/// Execute one buffer period cleanly (`EventDriven`: full `buffer_frame_count`; `Poll/Shared`: `buffer - padding`).
pub fn render_one_period<C: WasapiClientOps>(
    client: &C,
    state: &mut RenderLoopState,
    channels: &mut RenderChannels,
    telemetry: &AtomicTelemetry,
    events_tx: &Sender<RenderEvent>,
) -> Result<(), EngineError> {
    let frames_to_write = match state.backend {
        OutputBackendInfo::WasapiExclusiveEvent => state.buffer_frame_count,
        _ => {
            let padding = client.get_current_padding()?;
            state.buffer_frame_count.saturating_sub(padding)
        }
    };

    if frames_to_write > 0 {
        let block_align = state.block_align;
        client.write_buffer(frames_to_write, block_align, |dst| {
            state.fill_period_zero_alloc(frames_to_write, dst, channels, telemetry);
        })?;
    }

    let clock_pos = client.get_clock_position()?;
    state.publish_clock_and_check_drain(clock_pos, telemetry, events_tx);
    Ok(())
}

#[inline]
const fn stream_frames_from_clock(clock_pos: u64, sample_rate: u32, clock_freq: u64) -> u64 {
    let num = (clock_pos as u128) * (sample_rate as u128);
    match num.checked_div(clock_freq as u128) {
        Some(q) => q as u64,
        None => 0,
    }
}
