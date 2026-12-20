//! Clean-room Windows COM binary ABI definitions and RAII wrapper for ASIO drivers (`IASIO`).
//!
//! All calls to an `IASIO` COM pointer MUST execute exclusively on a COM Single-Threaded Apartment
//! (`COINIT_APARTMENTTHREADED`) thread matching the hardware driver's lifetime (`INV-5`).

use std::ffi::{CStr, c_char, c_void};
use std::mem::zeroed;
use std::ptr::{NonNull, null_mut};

use bp_engine::EngineError;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSIDFromString, CoGetClassObject, IClassFactory,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_OVERLAPPED};
use windows::core::{GUID, HSTRING, Interface, w};

pub const ASE_OK: i32 = 0;
pub const ASE_SUCCESS: i32 = 0x3f48_47a0;
pub const ASIO_TRUE: i32 = 1;
pub const ASIO_FALSE: i32 = 0;

pub const K_ASIO_SELECTOR_SUPPORTED: i32 = 1;
pub const K_ASIO_ENGINE_VERSION: i32 = 2;
pub const K_ASIO_RESET_REQUEST: i32 = 3;
pub const K_ASIO_BUFFER_SIZE_CHANGE: i32 = 4;
pub const K_ASIO_RESYNC_REQUEST: i32 = 5;
pub const K_ASIO_LATENCIES_CHANGED: i32 = 6;
pub const K_ASIO_SUPPORTS_TIME_INFO: i32 = 7;

pub const K_ASIO_SET_IO_FORMAT: i32 = 0x2311_1961;
pub const K_ASIO_GET_IO_FORMAT: i32 = 0x2311_1983;
pub const K_ASIO_CAN_DO_IO_FORMAT: i32 = 0x2311_2004;

pub const K_ASIO_PCM_FORMAT: i32 = 0;
pub const K_ASIO_DSD_FORMAT: i32 = 1;

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct AsioBufferInfo {
    pub is_input: i32,
    pub channel_num: i32,
    pub buffers: [*mut c_void; 2],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct AsioChannelInfo {
    pub channel: i32,
    pub is_input: i32,
    pub is_active: i32,
    pub channel_group: i32,
    pub sample_type: i32,
    pub name: [c_char; 32],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct AsioIoFormat {
    pub format_type: i32,
    pub future: [u8; 508],
}

impl AsioIoFormat {
    #[must_use]
    pub const fn pcm() -> Self {
        Self {
            format_type: K_ASIO_PCM_FORMAT,
            future: [0u8; 508],
        }
    }

    #[must_use]
    pub const fn dsd() -> Self {
        Self {
            format_type: K_ASIO_DSD_FORMAT,
            future: [0u8; 508],
        }
    }
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct AsioSamples {
    pub hi: u32,
    pub lo: u32,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct AsioTimeStamp {
    pub hi: u32,
    pub lo: u32,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct AsioClockSource {
    pub index: i32,
    pub associated_channel: i32,
    pub associated_group: i32,
    pub is_current_source: i32,
    pub name: [c_char; 32],
}

#[repr(C, packed(4))]
pub struct AsioCallbacks {
    pub buffer_switch: Option<unsafe extern "C" fn(i32, i32)>,
    pub sample_rate_did_change: Option<unsafe extern "C" fn(f64)>,
    pub asio_message: Option<unsafe extern "C" fn(i32, i32, *mut c_void, *mut f64) -> i32>,
    pub buffer_switch_time_info: Option<unsafe extern "C" fn(*mut c_void, i32, i32) -> *mut c_void>,
}

/// Binary COM virtual method table for `IASIO` (`IUnknown` slots 0..2 + `IASIO` slots 3..23).
#[repr(C)]
struct IAsioVtbl {
    // IUnknown
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    // IASIO
    init: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    get_driver_name: unsafe extern "system" fn(*mut c_void, *mut c_char),
    get_driver_version: unsafe extern "system" fn(*mut c_void) -> i32,
    get_error_message: unsafe extern "system" fn(*mut c_void, *mut c_char),
    start: unsafe extern "system" fn(*mut c_void) -> i32,
    stop: unsafe extern "system" fn(*mut c_void) -> i32,
    get_channels: unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32) -> i32,
    get_latencies: unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32) -> i32,
    get_buffer_size:
        unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32, *mut i32, *mut i32) -> i32,
    can_sample_rate: unsafe extern "system" fn(*mut c_void, f64) -> i32,
    get_sample_rate: unsafe extern "system" fn(*mut c_void, *mut f64) -> i32,
    set_sample_rate: unsafe extern "system" fn(*mut c_void, f64) -> i32,
    get_clock_sources:
        unsafe extern "system" fn(*mut c_void, *mut AsioClockSource, *mut i32) -> i32,
    set_clock_source: unsafe extern "system" fn(*mut c_void, i32) -> i32,
    get_sample_position:
        unsafe extern "system" fn(*mut c_void, *mut AsioSamples, *mut AsioTimeStamp) -> i32,
    get_channel_info: unsafe extern "system" fn(*mut c_void, *mut AsioChannelInfo) -> i32,
    create_buffers: unsafe extern "system" fn(
        *mut c_void,
        *mut AsioBufferInfo,
        i32,
        i32,
        *mut AsioCallbacks,
    ) -> i32,
    dispose_buffers: unsafe extern "system" fn(*mut c_void) -> i32,
    control_panel: unsafe extern "system" fn(*mut c_void) -> i32,
    future: unsafe extern "system" fn(*mut c_void, i32, *mut c_void) -> i32,
    output_ready: unsafe extern "system" fn(*mut c_void) -> i32,
}

#[repr(C)]
struct IAsioRaw {
    vtbl: *const IAsioVtbl,
}

/// Safe RAII handle to an active COM `IASIO` instance on the current STA thread.
pub struct AsioComDriver {
    ptr: NonNull<IAsioRaw>,
    hwnd: Option<windows::Win32::Foundation::HWND>,
    buffers_created: bool,
    started: bool,
}

impl AsioComDriver {
    /// Instantiate an ASIO driver COM server from its registry CLSID on the calling STA thread.
    pub fn create(clsid_str: &str) -> Result<Self, EngineError> {
        let h = HSTRING::from(clsid_str);
        let clsid = unsafe { CLSIDFromString(&h) }.map_err(|e| EngineError::ComError {
            context: format!("CLSIDFromString({clsid_str})"),
            hresult: e.code().0,
        })?;

        let factory: IClassFactory = unsafe {
            CoGetClassObject(&clsid, CLSCTX_INPROC_SERVER, None)
        }
        .map_err(|e| EngineError::ComError {
            context: format!("CoGetClassObject(ASIO {clsid_str})"),
            hresult: e.code().0,
        })?;

        let mut raw: *mut c_void = null_mut();
        let hr = unsafe {
            (Interface::vtable(&factory).CreateInstance)(
                Interface::as_raw(&factory),
                null_mut(),
                &clsid,
                &mut raw,
            )
        };
        if hr.is_err() {
            return Err(EngineError::ComError {
                context: format!("IClassFactory::CreateInstance(ASIO {clsid_str})"),
                hresult: hr.0,
            });
        }

        let ptr =
            NonNull::new(raw.cast::<IAsioRaw>()).ok_or_else(|| EngineError::InvalidState {
                message: format!("ASIO driver {clsid_str} returned null COM pointer"),
            })?;

        Ok(Self {
            ptr,
            hwnd: None,
            buffers_created: false,
            started: false,
        })
    }

    #[inline]
    fn vtbl(&self) -> &IAsioVtbl {
        // SAFETY: `self.ptr` is non-null COM interface whose first pointer field is its vtable.
        unsafe { &*(*self.ptr.as_ptr()).vtbl }
    }

    #[inline]
    fn as_raw(&self) -> *mut c_void {
        self.ptr.as_ptr().cast()
    }

    pub fn driver_name(&self) -> String {
        let mut buf = [0 as c_char; 32];
        unsafe { (self.vtbl().get_driver_name)(self.as_raw(), buf.as_mut_ptr()) };
        buf[buf.len() - 1] = 0;
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_owned()
    }

    pub fn driver_version(&self) -> i32 {
        unsafe { (self.vtbl().get_driver_version)(self.as_raw()) }
    }

    pub fn last_error_message(&self) -> String {
        let mut buf = [0 as c_char; 128];
        unsafe { (self.vtbl().get_error_message)(self.as_raw(), buf.as_mut_ptr()) };
        buf[buf.len() - 1] = 0;
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_owned()
    }

    pub fn init(&mut self) -> Result<(), EngineError> {
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("bitperfect-asio"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }
        .ok();
        let sys_handle = hwnd.map_or(null_mut(), |h| h.0);
        let ok = unsafe { (self.vtbl().init)(self.as_raw(), sys_handle) };
        if ok != 0 {
            self.hwnd = hwnd;
            return Ok(());
        }
        if let Some(h) = hwnd {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
        let ok_null = unsafe { (self.vtbl().init)(self.as_raw(), null_mut()) };
        if ok_null != 0 {
            Ok(())
        } else {
            let msg = self.last_error_message();
            Err(EngineError::InvalidState {
                message: if msg.is_empty() {
                    "IASIO::init failed (no hardware connected or driver in use)".to_owned()
                } else {
                    format!("IASIO::init failed: {msg}")
                },
            })
        }
    }

    pub fn get_channels(&self) -> Result<(i32, i32), EngineError> {
        let mut inputs = 0i32;
        let mut outputs = 0i32;
        let rc = unsafe { (self.vtbl().get_channels)(self.as_raw(), &mut inputs, &mut outputs) };
        self.check_asio_err("IASIO::getChannels", rc)?;
        Ok((inputs, outputs))
    }

    pub fn get_buffer_size(&self) -> Result<(i32, i32, i32, i32), EngineError> {
        let (mut min_sz, mut max_sz, mut pref_sz, mut gran) = (0i32, 0i32, 0i32, 0i32);
        let rc = unsafe {
            (self.vtbl().get_buffer_size)(
                self.as_raw(),
                &mut min_sz,
                &mut max_sz,
                &mut pref_sz,
                &mut gran,
            )
        };
        self.check_asio_err("IASIO::getBufferSize", rc)?;
        Ok((min_sz, max_sz, pref_sz, gran))
    }

    pub fn get_latencies(&self) -> Result<(i32, i32), EngineError> {
        let (mut input_lat, mut output_lat) = (0i32, 0i32);
        let rc =
            unsafe { (self.vtbl().get_latencies)(self.as_raw(), &mut input_lat, &mut output_lat) };
        self.check_asio_err("IASIO::getLatencies", rc)?;
        Ok((input_lat, output_lat))
    }

    pub fn can_sample_rate(&self, rate: f64) -> bool {
        let rc = unsafe { (self.vtbl().can_sample_rate)(self.as_raw(), rate) };
        rc == ASE_OK
    }

    pub fn set_sample_rate(&self, rate: f64) -> Result<(), EngineError> {
        let rc = unsafe { (self.vtbl().set_sample_rate)(self.as_raw(), rate) };
        self.check_asio_err("IASIO::setSampleRate", rc)
    }

    pub fn get_channel_info(
        &self,
        is_input: bool,
        channel: i32,
    ) -> Result<AsioChannelInfo, EngineError> {
        let mut info: AsioChannelInfo = unsafe { zeroed() };
        info.channel = channel;
        info.is_input = if is_input { ASIO_TRUE } else { ASIO_FALSE };
        let rc = unsafe { (self.vtbl().get_channel_info)(self.as_raw(), &mut info) };
        self.check_asio_err("IASIO::getChannelInfo", rc)?;
        Ok(info)
    }

    pub fn supports_dsd_io_format(&self) -> bool {
        let mut fmt = AsioIoFormat::dsd();
        let rc = unsafe {
            (self.vtbl().future)(
                self.as_raw(),
                K_ASIO_CAN_DO_IO_FORMAT,
                (&raw mut fmt).cast(),
            )
        };
        rc == ASE_SUCCESS
    }

    pub fn set_io_format_dsd(&self, dsd: bool) -> Result<(), EngineError> {
        let mut fmt = if dsd {
            AsioIoFormat::dsd()
        } else {
            AsioIoFormat::pcm()
        };
        let rc = unsafe {
            (self.vtbl().future)(self.as_raw(), K_ASIO_SET_IO_FORMAT, (&raw mut fmt).cast())
        };
        if rc == ASE_SUCCESS || rc == ASE_OK {
            Ok(())
        } else {
            Err(EngineError::InvalidState {
                message: format!(
                    "IASIO::future(kAsioSetIoFormat) rejected mode ({rc}): {}",
                    self.last_error_message()
                ),
            })
        }
    }

    pub fn create_buffers(
        &mut self,
        buffer_infos: &mut [AsioBufferInfo],
        buffer_size: i32,
        callbacks: &mut AsioCallbacks,
    ) -> Result<(), EngineError> {
        let num_ch = i32::try_from(buffer_infos.len()).unwrap_or(0);
        let rc = unsafe {
            (self.vtbl().create_buffers)(
                self.as_raw(),
                buffer_infos.as_mut_ptr(),
                num_ch,
                buffer_size,
                callbacks,
            )
        };
        self.check_asio_err("IASIO::createBuffers", rc)?;
        self.buffers_created = true;
        Ok(())
    }

    pub fn dispose_buffers(&mut self) {
        if self.buffers_created {
            unsafe {
                let _ = (self.vtbl().dispose_buffers)(self.as_raw());
            }
            self.buffers_created = false;
        }
    }

    pub fn start(&mut self) -> Result<(), EngineError> {
        let rc = unsafe { (self.vtbl().start)(self.as_raw()) };
        self.check_asio_err("IASIO::start", rc)?;
        self.started = true;
        Ok(())
    }

    pub fn stop(&mut self) {
        if self.started {
            unsafe {
                let _ = (self.vtbl().stop)(self.as_raw());
            }
            self.started = false;
        }
    }

    #[inline]
    pub fn output_ready(&self) {
        unsafe {
            let _ = (self.vtbl().output_ready)(self.as_raw());
        }
    }

    fn check_asio_err(&self, context: &str, rc: i32) -> Result<(), EngineError> {
        if rc == ASE_OK || rc == ASE_SUCCESS {
            Ok(())
        } else {
            let msg = self.last_error_message();
            Err(EngineError::InvalidState {
                message: if msg.is_empty() {
                    format!("{context} failed with ASIOError {rc}")
                } else {
                    format!("{context} failed ({rc}): {msg}")
                },
            })
        }
    }
}

impl Drop for AsioComDriver {
    fn drop(&mut self) {
        self.stop();
        self.dispose_buffers();
        unsafe {
            let _ = (self.vtbl().release)(self.as_raw());
        }
        if let Some(h) = self.hwnd.take() {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::mem::size_of;

    use super::*;

    #[test]
    fn asio_c_abi_struct_sizes_match_spec() {
        // ASIOIoFormat must be exact 512 bytes.
        assert_eq!(size_of::<AsioIoFormat>(), 512);
        // ASIOChannelInfo = 5 * i32 (20 bytes) + 32 char = 52 bytes under pack(4).
        assert_eq!(size_of::<AsioChannelInfo>(), 52);
        // ASIOBufferInfo on x64 with pack(4) = 4 + 4 + 8 + 8 = 24 bytes.
        assert_eq!(
            size_of::<AsioBufferInfo>(),
            4 + 4 + 2 * size_of::<*mut c_void>()
        );
        assert_eq!(size_of::<AsioCallbacks>(), 4 * size_of::<*const c_void>());
    }
}
