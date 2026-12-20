//! Dedicated `COM MTA` Device Watcher thread wrapping `IMMNotificationClient`.
//!
//! RPC callbacks ONLY construct lightweight `DeviceEvent` values and forward them via
//! `try_send` — never acquiring audio sessions or blocking Windows RPC threads.

use std::sync::Arc;
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Sender, bounded};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::{PCWSTR, Result as WinResult, implement};

use crate::output::traits::DeviceEvent;
use crate::output::wasapi::session::ComApartmentGuard;

#[implement(IMMNotificationClient)]
struct NotificationClient {
    events_tx: Sender<DeviceEvent>,
}

impl IMMNotificationClient_Impl for NotificationClient_Impl {
    fn OnDeviceStateChanged(
        &self,
        pwstrdeviceid: &PCWSTR,
        dwnewstate: windows::Win32::Media::Audio::DEVICE_STATE,
    ) -> WinResult<()> {
        if let Ok(id) = unsafe { pwstrdeviceid.to_string() } {
            let active = dwnewstate == DEVICE_STATE_ACTIVE;
            let _ = self.events_tx.try_send(DeviceEvent::StateChanged {
                device_id: id,
                active,
            });
        }
        Ok(())
    }

    fn OnDeviceAdded(&self, pwstrdeviceid: &PCWSTR) -> WinResult<()> {
        if let Ok(id) = unsafe { pwstrdeviceid.to_string() } {
            let _ = self.events_tx.try_send(DeviceEvent::Added(id));
        }
        Ok(())
    }

    fn OnDeviceRemoved(&self, pwstrdeviceid: &PCWSTR) -> WinResult<()> {
        if let Ok(id) = unsafe { pwstrdeviceid.to_string() } {
            let _ = self.events_tx.try_send(DeviceEvent::Removed(id));
        }
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        pwstrdefaultdeviceid: &PCWSTR,
    ) -> WinResult<()> {
        if flow == eRender && role == windows::Win32::Media::Audio::eConsole {
            let id = if pwstrdefaultdeviceid.is_null() {
                None
            } else {
                unsafe { pwstrdefaultdeviceid.to_string() }.ok()
            };
            let _ = self
                .events_tx
                .try_send(DeviceEvent::DefaultRenderChanged(id));
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _pwstrdeviceid: &PCWSTR, _key: &PROPERTYKEY) -> WinResult<()> {
        Ok(())
    }
}

/// Background COM MTA watcher that emits `DeviceEvent`s when audio endpoints plug/unplug.
pub struct WasapiDeviceWatcher {
    stop_tx: Sender<()>,
    join_handle: Option<JoinHandle<()>>,
}

impl WasapiDeviceWatcher {
    /// Start the dedicated `bp-device-watcher` thread.
    #[must_use]
    pub fn start(events_tx: Sender<DeviceEvent>) -> Self {
        let (stop_tx, stop_rx) = bounded::<()>(1);
        let events_tx = Arc::new(events_tx);

        let join_handle = thread::Builder::new()
            .name("bp-device-watcher".to_owned())
            .spawn(move || {
                let Ok(_com) = ComApartmentGuard::mta() else {
                    return;
                };
                unsafe {
                    let Ok(enumerator): WinResult<IMMDeviceEnumerator> =
                        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    else {
                        return;
                    };
                    let client: IMMNotificationClient = NotificationClient {
                        events_tx: (*events_tx).clone(),
                    }
                    .into();
                    if enumerator
                        .RegisterEndpointNotificationCallback(&client)
                        .is_ok()
                    {
                        let _ = stop_rx.recv();
                        let _ = enumerator.UnregisterEndpointNotificationCallback(&client);
                    }
                }
            })
            .ok();

        Self {
            stop_tx,
            join_handle,
        }
    }
}

impl Drop for WasapiDeviceWatcher {
    fn drop(&mut self) {
        let _ = self.stop_tx.try_send(());
        if let Some(h) = self.join_handle.take() {
            let _ = h.join();
        }
    }
}
