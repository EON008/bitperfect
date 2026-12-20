//! Dedicated `COM STA` ASIO render session (`INV-4` zero-alloc `bufferSwitch` + `INV-5` STA isolation).

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use bp_engine::output::wasapi::session::RenderLoopState;
use bp_engine::output::{OutputSession, RenderCommand, RenderEvent, SessionConfig};
use bp_engine::pipeline::block::RenderChannels;
use bp_engine::pipeline::telemetry::AtomicTelemetry;
use bp_engine::{EngineError, LatencyTier, OutputBackendInfo, SampleFormat};
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded, unbounded};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use crate::backend::ComStaGuard;
use crate::com::{
    ASIO_FALSE, AsioBufferInfo, AsioCallbacks, AsioComDriver, K_ASIO_BUFFER_SIZE_CHANGE,
    K_ASIO_ENGINE_VERSION, K_ASIO_LATENCIES_CHANGED, K_ASIO_RESET_REQUEST, K_ASIO_RESYNC_REQUEST,
    K_ASIO_SELECTOR_SUPPORTED, K_ASIO_SUPPORTS_TIME_INFO,
};
use crate::planar::{AsioSampleType, deinterleave_block_to_asio_raw_ptrs, silence_byte_for_asio};

static ASIO_OPEN_GATE: Mutex<()> = Mutex::new(());
static ACTIVE_RT_CTX: AtomicPtr<AsioRtShared> = AtomicPtr::new(null_mut());
static IN_CALLBACK: AtomicUsize = AtomicUsize::new(0);

struct WinEvent {
    raw: isize,
}

impl WinEvent {
    fn create() -> Result<Self, EngineError> {
        let h = unsafe { CreateEventW(None, false, false, None) }.map_err(|e| {
            EngineError::WindowsError {
                context: "CreateEventW(ASIO cmd wake)".to_owned(),
                code: e.code().0,
            }
        })?;
        Ok(Self { raw: h.0 as isize })
    }

    fn as_handle(&self) -> HANDLE {
        HANDLE(self.raw as *mut c_void)
    }

    fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.as_handle());
        }
    }
}

impl Drop for WinEvent {
    fn drop(&mut self) {
        let h = self.as_handle();
        if !h.is_invalid() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
}

struct AsioRtShared {
    paused_locked: AtomicBool,
    callback_reentry: AtomicBool,
    reset_requested: AtomicBool,
    driver_raw: *const AsioComDriver,
    buffers_half_0: Vec<*mut c_void>,
    buffers_half_1: Vec<*mut c_void>,
    total_driver_out_channels: usize,
    active_audio_channels: usize,
    engine_frames_per_cb: u32,
    output_latency_frames: u64,
    src_format: SampleFormat,
    dst_type: AsioSampleType,
    interleaved_scratch: Vec<u8>,
    state: RenderLoopState,
    channels: Option<RenderChannels>,
    telemetry: Arc<AtomicTelemetry>,
    events_tx: Sender<RenderEvent>,
}

struct CallbackEnterGuard;
impl Drop for CallbackEnterGuard {
    fn drop(&mut self) {
        IN_CALLBACK.fetch_sub(1, Ordering::AcqRel);
    }
}

unsafe extern "C" fn asio_buffer_switch(double_buffer_index: i32, _direct_process: i32) {
    IN_CALLBACK.fetch_add(1, Ordering::AcqRel);
    let _guard = CallbackEnterGuard;

    let ptr = ACTIVE_RT_CTX.load(Ordering::Acquire);
    if ptr.is_null() {
        return;
    }

    // SAFETY: `ptr` remains valid while driver is running; STA thread waits for `stop()` +
    // `IN_CALLBACK == 0` before clearing `ACTIVE_RT_CTX` or dropping `Box<AsioRtShared>`.
    let ctx = unsafe { &mut *ptr };
    if ctx
        .callback_reentry
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    let half_ptrs = if double_buffer_index == 0 {
        &ctx.buffers_half_0
    } else {
        &ctx.buffers_half_1
    };

    if ctx.paused_locked.load(Ordering::Acquire) {
        let sil = silence_byte_for_asio(ctx.dst_type);
        let plane_bytes = if ctx.src_format == SampleFormat::DsdRaw {
            ctx.engine_frames_per_cb as usize * 2
        } else {
            ctx.engine_frames_per_cb as usize * ctx.dst_type.bytes_per_sample()
        };
        for &p in half_ptrs.iter().take(ctx.total_driver_out_channels) {
            if !p.is_null() {
                unsafe { std::ptr::write_bytes(p.cast::<u8>(), sil, plane_bytes) };
            }
        }
        ctx.callback_reentry.store(false, Ordering::Release);
        return;
    }

    if let Some(channels) = ctx.channels.as_mut() {
        let frames = ctx.engine_frames_per_cb;
        let needed_bytes = frames as usize * ctx.state.block_align;
        if ctx.interleaved_scratch.len() >= needed_bytes {
            ctx.state.fill_period_zero_alloc(
                frames,
                &mut ctx.interleaved_scratch[..needed_bytes],
                channels,
                &ctx.telemetry,
            );
            let active_ch = ctx.active_audio_channels.min(half_ptrs.len());
            if unsafe {
                deinterleave_block_to_asio_raw_ptrs(
                    &ctx.interleaved_scratch[..needed_bytes],
                    ctx.src_format,
                    ctx.dst_type,
                    active_ch,
                    frames as usize,
                    &half_ptrs[..active_ch],
                )
            }
            .is_err()
            {
                let sil = silence_byte_for_asio(ctx.dst_type);
                let plane_bytes = if ctx.src_format == SampleFormat::DsdRaw {
                    frames as usize * 2
                } else {
                    frames as usize * ctx.dst_type.bytes_per_sample()
                };
                for &p in half_ptrs.iter().take(ctx.total_driver_out_channels) {
                    if !p.is_null() {
                        unsafe { std::ptr::write_bytes(p.cast::<u8>(), sil, plane_bytes) };
                    }
                }
            }

            // Fill any remaining inactive driver output channels with digital silence cleanly.
            if ctx.total_driver_out_channels > active_ch {
                let sil = silence_byte_for_asio(ctx.dst_type);
                let plane_bytes = if ctx.src_format == SampleFormat::DsdRaw {
                    frames as usize * 2
                } else {
                    frames as usize * ctx.dst_type.bytes_per_sample()
                };
                for &p in &half_ptrs[active_ch..ctx.total_driver_out_channels] {
                    if !p.is_null() {
                        unsafe { std::ptr::write_bytes(p.cast::<u8>(), sil, plane_bytes) };
                    }
                }
            }

            let lag = ctx.output_latency_frames.max(u64::from(frames));
            let dac_clock = ctx.state.stream_frames_written.saturating_sub(lag);
            ctx.state
                .publish_clock_and_check_drain(dac_clock, &ctx.telemetry, &ctx.events_tx);
        }
    }

    if !ctx.driver_raw.is_null() {
        unsafe { (&*ctx.driver_raw).output_ready() };
    }
    ctx.callback_reentry.store(false, Ordering::Release);
}

unsafe extern "C" fn asio_buffer_switch_time_info(
    _params: *mut c_void,
    double_buffer_index: i32,
    direct_process: i32,
) -> *mut c_void {
    unsafe { asio_buffer_switch(double_buffer_index, direct_process) };
    null_mut()
}

unsafe extern "C" fn asio_sample_rate_did_change(_rate: f64) {}

unsafe extern "C" fn asio_message(
    selector: i32,
    value: i32,
    _message: *mut c_void,
    _opt: *mut f64,
) -> i32 {
    match selector {
        K_ASIO_SELECTOR_SUPPORTED => match value {
            K_ASIO_SELECTOR_SUPPORTED
            | K_ASIO_ENGINE_VERSION
            | K_ASIO_RESET_REQUEST
            | K_ASIO_BUFFER_SIZE_CHANGE
            | K_ASIO_RESYNC_REQUEST
            | K_ASIO_LATENCIES_CHANGED
            | K_ASIO_SUPPORTS_TIME_INFO => 1,
            _ => 0,
        },
        K_ASIO_ENGINE_VERSION => 2,
        K_ASIO_SUPPORTS_TIME_INFO => 1,
        K_ASIO_RESET_REQUEST | K_ASIO_BUFFER_SIZE_CHANGE | K_ASIO_RESYNC_REQUEST => {
            let ptr = ACTIVE_RT_CTX.load(Ordering::Acquire);
            if !ptr.is_null() {
                unsafe { (*ptr).reset_requested.store(true, Ordering::Release) };
            }
            1
        }
        _ => 0,
    }
}

pub struct AsioSession {
    cmd_tx: Sender<RenderCommand>,
    wake_event: Arc<WinEvent>,
    hardware_frames: u32,
    join_handle: Option<JoinHandle<RenderChannels>>,
}

impl AsioSession {
    pub fn spawn(
        clsid: String,
        config: SessionConfig,
        channels: RenderChannels,
        telemetry: Arc<AtomicTelemetry>,
        events_tx: Sender<RenderEvent>,
    ) -> Result<Box<dyn OutputSession>, (EngineError, RenderChannels)> {
        let wake_event = match WinEvent::create() {
            Ok(ev) => Arc::new(ev),
            Err(err) => return Err((err, channels)),
        };
        let wake_worker = Arc::clone(&wake_event);

        let (cmd_tx, cmd_rx) = unbounded();
        let (init_tx, init_rx) = bounded::<Result<u32, EngineError>>(1);
        let channels_slot = Arc::new(Mutex::new(Some(channels)));
        let channels_worker = Arc::clone(&channels_slot);

        let join_handle =
            match thread::Builder::new()
                .name("bp-asio-sta".to_owned())
                .spawn(move || {
                    let channels = channels_worker
                        .lock()
                        .ok()
                        .and_then(|mut g| g.take())
                        .unwrap_or_else(empty_render_channels);
                    run_asio_sta_thread(
                        clsid,
                        config,
                        channels,
                        telemetry,
                        events_tx,
                        cmd_rx,
                        wake_worker,
                        init_tx,
                    )
                }) {
                Ok(h) => h,
                Err(source) => {
                    let recovered = channels_slot
                        .lock()
                        .ok()
                        .and_then(|mut g| g.take())
                        .unwrap_or_else(empty_render_channels);
                    return Err((EngineError::Io { path: None, source }, recovered));
                }
            };

        match init_rx.recv() {
            Ok(Ok(hardware_frames)) => Ok(Box::new(Self {
                cmd_tx,
                wake_event,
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

impl OutputSession for AsioSession {
    fn hardware_buffer_frames(&self) -> u32 {
        self.hardware_frames
    }

    fn signal_stop(&self) {
        self.wake_event.signal();
    }

    fn pause_locked(&mut self) -> Result<(u64, u64), EngineError> {
        let (reply_tx, reply_rx) = bounded(1);
        self.cmd_tx
            .send(RenderCommand::PauseLocked { reply: reply_tx })
            .map_err(|_| EngineError::ChannelClosed)?;
        self.wake_event.signal();
        reply_rx.recv().map_err(|_| EngineError::ChannelClosed)?
    }

    fn resume_locked(&mut self) -> Result<(), EngineError> {
        let (reply_tx, reply_rx) = bounded(1);
        self.cmd_tx
            .send(RenderCommand::ResumeLocked { reply: reply_tx })
            .map_err(|_| EngineError::ChannelClosed)?;
        self.wake_event.signal();
        reply_rx.recv().map_err(|_| EngineError::ChannelClosed)?
    }

    fn flush_stale_blocks(&mut self, min_gen: u64) -> Result<(), EngineError> {
        let (reply_tx, reply_rx) = bounded(1);
        self.cmd_tx
            .send(RenderCommand::FlushStaleBlocks {
                min_gen,
                reply: reply_tx,
            })
            .map_err(|_| EngineError::ChannelClosed)?;
        self.wake_event.signal();
        reply_rx.recv().map_err(|_| EngineError::ChannelClosed)
    }

    fn set_hardware_volume_db(&mut self, _db: f32) -> Result<(), EngineError> {
        Ok(())
    }

    fn close_and_join(mut self: Box<Self>) -> Result<RenderChannels, EngineError> {
        let _ = self.cmd_tx.send(RenderCommand::Shutdown);
        self.wake_event.signal();
        if let Some(h) = self.join_handle.take() {
            h.join().map_err(|_| EngineError::ChannelClosed)
        } else {
            Err(EngineError::ChannelClosed)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_asio_sta_thread(
    clsid: String,
    config: SessionConfig,
    channels: RenderChannels,
    telemetry: Arc<AtomicTelemetry>,
    events_tx: Sender<RenderEvent>,
    cmd_rx: Receiver<RenderCommand>,
    wake_event: Arc<WinEvent>,
    init_tx: Sender<Result<u32, EngineError>>,
) -> RenderChannels {
    let _gate = ASIO_OPEN_GATE.lock().ok();
    let _sta_guard = match ComStaGuard::sta() {
        Ok(g) => g,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return channels;
        }
    };

    let mut driver = match AsioComDriver::create(&clsid) {
        Ok(d) => d,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return channels;
        }
    };
    if let Err(err) = driver.init() {
        let _ = init_tx.send(Err(err));
        return channels;
    }

    let spec = config.negotiated.output_spec;
    let is_dsd = spec.sample_format == SampleFormat::DsdRaw;

    if is_dsd {
        if let Err(err) = driver.set_io_format_dsd(true) {
            let _ = init_tx.send(Err(err));
            return channels;
        }
        let dsd_rate = f64::from(spec.sample_rate) * 16.0;
        if let Err(err) = driver.set_sample_rate(dsd_rate) {
            let _ = init_tx.send(Err(err));
            return channels;
        }
    } else {
        let _ = driver.set_io_format_dsd(false);
        if let Err(err) = driver.set_sample_rate(f64::from(spec.sample_rate)) {
            let _ = init_tx.send(Err(err));
            return channels;
        }
    }

    let (_in_ch, out_ch_i32) = match driver.get_channels() {
        Ok(v) => v,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return channels;
        }
    };
    let out_ch = usize::try_from(out_ch_i32).unwrap_or(0);
    let active_ch = usize::from(spec.channels);
    if out_ch < active_ch || active_ch == 0 {
        let _ = init_tx.send(Err(EngineError::UnsupportedHardwareFormat {
            device: config.device_name,
            requested: spec,
        }));
        return channels;
    }

    let ch_info = match driver.get_channel_info(false, 0) {
        Ok(info) => info,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return channels;
        }
    };
    let Some(dst_type) = AsioSampleType::from_raw(ch_info.sample_type) else {
        let _ = init_tx.send(Err(EngineError::UnsupportedHardwareFormat {
            device: config.device_name,
            requested: spec,
        }));
        return channels;
    };

    let (min_sz, max_sz, pref_sz, gran) = match driver.get_buffer_size() {
        Ok(v) => v,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return channels;
        }
    };
    let asio_buf_sz =
        choose_asio_buffer_size(min_sz, max_sz, pref_sz, gran, config.latency_tier, is_dsd);
    let engine_frames_per_cb = if is_dsd {
        u32::try_from((asio_buf_sz / 16).max(1)).unwrap_or(256)
    } else {
        u32::try_from(asio_buf_sz.max(1)).unwrap_or(512)
    };

    let alloc_ch = active_ch.min(out_ch);
    let mut buf_infos: Vec<AsioBufferInfo> = (0..alloc_ch)
        .map(|ch| AsioBufferInfo {
            is_input: ASIO_FALSE,
            channel_num: ch as i32,
            buffers: [null_mut(), null_mut()],
        })
        .collect();

    let mut callbacks = AsioCallbacks {
        buffer_switch: Some(asio_buffer_switch),
        sample_rate_did_change: Some(asio_sample_rate_did_change),
        asio_message: Some(asio_message),
        buffer_switch_time_info: Some(asio_buffer_switch_time_info),
    };

    if let Err(err) = driver.create_buffers(&mut buf_infos, asio_buf_sz, &mut callbacks) {
        let _ = init_tx.send(Err(err));
        return channels;
    }

    let (_, output_lat_raw) = driver.get_latencies().unwrap_or((0, asio_buf_sz));
    let output_latency_frames = if is_dsd {
        u64::try_from((output_lat_raw / 16).max(1)).unwrap_or(u64::from(engine_frames_per_cb))
    } else {
        u64::try_from(output_lat_raw.max(1)).unwrap_or(u64::from(engine_frames_per_cb))
    };

    let buffers_half_0: Vec<*mut c_void> = buf_infos.iter().map(|b| b.buffers[0]).collect();
    let buffers_half_1: Vec<*mut c_void> = buf_infos.iter().map(|b| b.buffers[1]).collect();

    let block_align = spec.block_align().max(1);
    let state = RenderLoopState::new(
        spec,
        OutputBackendInfo::AsioNative,
        engine_frames_per_cb,
        u64::from(spec.sample_rate.max(1)),
        config.clock_lock_silence_ms,
        config.generation,
        config.initial_track_id,
        config.initial_track_start_frame,
    );

    let rt_box = Box::new(AsioRtShared {
        paused_locked: AtomicBool::new(false),
        callback_reentry: AtomicBool::new(false),
        reset_requested: AtomicBool::new(false),
        driver_raw: &raw const driver,
        buffers_half_0,
        buffers_half_1,
        total_driver_out_channels: alloc_ch,
        active_audio_channels: active_ch,
        engine_frames_per_cb,
        output_latency_frames,
        src_format: spec.sample_format,
        dst_type,
        interleaved_scratch: vec![0u8; engine_frames_per_cb as usize * block_align],
        state,
        channels: Some(channels),
        telemetry: Arc::clone(&telemetry),
        events_tx: events_tx.clone(),
    });

    // Zero initial double-buffer halves cleanly before driver::start().
    let sil = silence_byte_for_asio(dst_type);
    let plane_bytes = if is_dsd {
        engine_frames_per_cb as usize * 2
    } else {
        engine_frames_per_cb as usize * dst_type.bytes_per_sample()
    };
    for &p in rt_box
        .buffers_half_0
        .iter()
        .chain(rt_box.buffers_half_1.iter())
    {
        if !p.is_null() {
            unsafe { std::ptr::write_bytes(p.cast::<u8>(), sil, plane_bytes) };
        }
    }

    let rt_ptr = Box::into_raw(rt_box);
    ACTIVE_RT_CTX.store(rt_ptr, Ordering::Release);

    if let Err(err) = driver.start() {
        ACTIVE_RT_CTX.store(null_mut(), Ordering::Release);
        wait_callbacks_idle();
        let recovered_box = unsafe { Box::from_raw(rt_ptr) };
        let recovered_ch = recovered_box.channels.unwrap_or_else(empty_render_channels);
        let _ = init_tx.send(Err(err));
        return recovered_ch;
    }

    let _ = init_tx.send(Ok(engine_frames_per_cb));

    // STA command + Win32 message pump loop.
    loop {
        pump_sta_messages();
        let _ = unsafe { WaitForSingleObject(wake_event.as_handle(), 50) };

        let rt_ref = unsafe { &*rt_ptr };
        if rt_ref.reset_requested.swap(false, Ordering::AcqRel) {
            let _ = events_tx.send(RenderEvent::DeviceLost {
                error: EngineError::DeviceInvalidated,
            });
            break;
        }

        let mut should_exit = false;
        loop {
            match cmd_rx.try_recv() {
                Ok(RenderCommand::PauseLocked { reply }) => {
                    rt_ref.paused_locked.store(true, Ordering::Release);
                    driver.stop();
                    wait_callbacks_idle();
                    telemetry.rt_clear_peaks();
                    let rt_mut = unsafe { &mut *rt_ptr };
                    let written = rt_mut
                        .state
                        .stream_frames_written
                        .saturating_sub(rt_mut.output_latency_frames);
                    let pos = rt_mut.state.pos_map.resolve(written).map_or(
                        (rt_mut.state.last_track_id, rt_mut.state.last_track_frame),
                        |(t, f, _, _)| (t, f),
                    );
                    let _ = reply.send(Ok(pos));
                }
                Ok(RenderCommand::ResumeLocked { reply }) => {
                    let rt_mut = unsafe { &mut *rt_ptr };
                    rt_mut.paused_locked.store(false, Ordering::Release);
                    let res = driver.start();
                    let _ = reply.send(res);
                }
                Ok(RenderCommand::FlushStaleBlocks { min_gen, reply }) => {
                    let was_running = !rt_ref.paused_locked.load(Ordering::Acquire);
                    if was_running {
                        rt_ref.paused_locked.store(true, Ordering::Release);
                        driver.stop();
                        wait_callbacks_idle();
                    }
                    let rt_mut = unsafe { &mut *rt_ptr };
                    if let Some(ch) = rt_mut.channels.as_mut() {
                        rt_mut.state.flush_stale_to_free(min_gen, ch);
                    }
                    if was_running {
                        rt_mut.paused_locked.store(false, Ordering::Release);
                        let _ = driver.start();
                    }
                    let _ = reply.send(());
                }
                Ok(RenderCommand::SetHardwareVolumeDb { reply, .. }) => {
                    let _ = reply.send(Ok(()));
                }
                Ok(RenderCommand::Shutdown) => {
                    should_exit = true;
                    break;
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }

        if should_exit {
            break;
        }
    }

    driver.stop();
    ACTIVE_RT_CTX.store(null_mut(), Ordering::Release);
    wait_callbacks_idle();
    driver.dispose_buffers();

    let mut finished_box = unsafe { Box::from_raw(rt_ptr) };
    let mut channels_out = finished_box
        .channels
        .take()
        .unwrap_or_else(empty_render_channels);
    if let Some(mut blk) = finished_box.state.current_block.take() {
        blk.reset_for_pool();
        let _ = channels_out.free_tx.push(blk);
    }
    drop(driver);
    channels_out
}

fn wait_callbacks_idle() {
    while IN_CALLBACK.load(Ordering::Acquire) > 0 {
        std::hint::spin_loop();
        thread::sleep(Duration::from_micros(200));
    }
}

fn pump_sta_messages() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn choose_asio_buffer_size(
    min_sz: i32,
    max_sz: i32,
    pref_sz: i32,
    gran: i32,
    tier: LatencyTier,
    is_dsd: bool,
) -> i32 {
    let min_v = min_sz.max(64);
    let max_v = max_sz.max(min_v);
    let pref_v = pref_sz.clamp(min_v, max_v);
    let raw = match tier {
        LatencyTier::Low => min_v,
        LatencyTier::Balanced => pref_v,
        LatencyTier::Safe => pref_v.saturating_mul(2).clamp(min_v, max_v),
    };
    let snapped = if gran > 0 {
        let offset = raw.saturating_sub(min_v);
        min_v + (offset / gran) * gran
    } else {
        raw
    };
    if is_dsd {
        // Align DSD bit count cleanly to a multiple of 16 (2 bytes per DoP-clocked frame).
        let aligned = (snapped / 16) * 16;
        aligned.clamp(min_v, max_v).max(16)
    } else {
        snapped.clamp(min_v, max_v)
    }
}

fn empty_render_channels() -> RenderChannels {
    RenderChannels::empty()
}
