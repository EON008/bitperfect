//! Windows OS integrations: persistent hidden-HWND SMTC, Power Lock, native file dialogs,
//! and WebView2 Pure Audio Mode lifecycle helpers.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use bp_engine::{EngineCommand, EngineHandle, PlaybackState};
use crossbeam_channel::{Sender, unbounded};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use windows::Foundation::TypedEventHandler;
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
    SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows::Win32::System::WinRT::{
    ISystemMediaTransportControlsInterop, RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
    IShellItem, IShellItemArray, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WM_APP,
    WM_DESTROY, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, factory, w};

const WM_APP_SMTC_SYNC: u32 = WM_APP + 1;
const WM_APP_SMTC_QUIT: u32 = WM_APP + 2;

/// Keeps Windows from entering standby while bit-perfect audio is actively playing.
pub struct PowerLock {
    active: AtomicBool,
}

impl PowerLock {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
        }
    }

    /// Synchronize execution-state sleep prevention with current engine [`PlaybackState`].
    pub fn set_playing(&self, playing: bool) {
        let prev = self.active.swap(playing, Ordering::SeqCst);
        if prev != playing {
            unsafe {
                if playing {
                    SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
                } else {
                    SetThreadExecutionState(ES_CONTINUOUS);
                }
            }
        }
    }
}

impl Drop for PowerLock {
    fn drop(&mut self) {
        self.set_playing(false);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SmtcMeta {
    pub title: String,
    pub artist: String,
    pub album: String,
}

enum SmtcCmd {
    State(PlaybackState),
    Meta(SmtcMeta),
}

/// Persistent hidden-HWND Windows System Media Transport Controls bridge.
///
/// Bound to an independent top-level hidden Win32 `HWND` on its own COM/WinRT STA pump thread so
/// Pure Audio Mode can destroy the WebView2 window cleanly without breaking hardware media keys.
pub struct SmtcController {
    cmd_tx: Sender<SmtcCmd>,
    hwnd_raw: Arc<AtomicIsize>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl SmtcController {
    /// Start the dedicated STA helper thread and hidden SMTC window.
    #[must_use]
    pub fn start(engine_handle: EngineHandle) -> Arc<Self> {
        let (cmd_tx, cmd_rx) = unbounded::<SmtcCmd>();
        let hwnd_raw = Arc::new(AtomicIsize::new(0));
        let hwnd_thread = Arc::clone(&hwnd_raw);

        let join = thread::Builder::new()
            .name("bp-win32-smtc".to_owned())
            .spawn(move || {
                run_smtc_sta_thread(engine_handle, cmd_rx, hwnd_thread);
            })
            .ok();

        Arc::new(Self {
            cmd_tx,
            hwnd_raw,
            join: Mutex::new(join),
        })
    }

    /// Update Windows SMTC playback badge (`Playing`, `Paused`, `Stopped`).
    pub fn update_playback_state(&self, state: PlaybackState) {
        let _ = self.cmd_tx.send(SmtcCmd::State(state));
        self.wake_sta();
    }

    /// Update Windows SMTC media overlay track metadata.
    pub fn update_metadata(&self, meta: SmtcMeta) {
        let _ = self.cmd_tx.send(SmtcCmd::Meta(meta));
        self.wake_sta();
    }

    fn wake_sta(&self) {
        let raw = self.hwnd_raw.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_SMTC_SYNC, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for SmtcController {
    fn drop(&mut self) {
        let raw = self.hwnd_raw.swap(0, Ordering::AcqRel);
        if raw != 0 {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_SMTC_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Ok(mut guard) = self.join.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

struct RoGuard(bool);
impl RoGuard {
    fn single_threaded() -> Self {
        let ok = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.is_ok();
        Self(ok)
    }
}
impl Drop for RoGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { RoUninitialize() };
        }
    }
}

unsafe extern "system" fn smtc_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_SMTC_QUIT => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn run_smtc_sta_thread(
    engine_handle: EngineHandle,
    cmd_rx: crossbeam_channel::Receiver<SmtcCmd>,
    hwnd_raw: Arc<AtomicIsize>,
) {
    let _ro = RoGuard::single_threaded();
    let class_name = w!("BitperfectSmtcHelperWindow");

    let hwnd = unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(smtc_wnd_proc),
            hInstance: hinstance.into(),
            hbrBackground: HBRUSH::default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("bitperfect SMTC Helper"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        ) else {
            return;
        };
        hwnd
    };

    hwnd_raw.store(hwnd.0 as isize, Ordering::Release);

    let smtc = unsafe {
        factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()
            .ok()
            .and_then(|interop| {
                interop
                    .GetForWindow::<SystemMediaTransportControls>(hwnd)
                    .ok()
            })
    };

    let mut _button_token = 0i64;
    if let Some(controls) = smtc.as_ref() {
        let _ = controls.SetIsEnabled(true);
        let _ = controls.SetIsPlayEnabled(true);
        let _ = controls.SetIsPauseEnabled(true);
        let _ = controls.SetIsStopEnabled(true);
        let _ = controls.SetIsNextEnabled(true);
        let _ = controls.SetIsPreviousEnabled(true);

        let eng = engine_handle.clone();
        let handler = TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_sender, args| {
            let Some(args) = args.as_ref() else {
                return Ok(());
            };
            if let Ok(button) = args.Button() {
                match button {
                    SystemMediaTransportControlsButton::Play => {
                        let snap = eng.snapshot();
                        if matches!(
                            snap.state,
                            PlaybackState::PausedLocked | PlaybackState::PausedReleased
                        ) {
                            let _ = eng.send(EngineCommand::Resume);
                        } else {
                            let _ = eng.send(EngineCommand::Play);
                        }
                    }
                    SystemMediaTransportControlsButton::Pause => {
                        let _ = eng.send(EngineCommand::Pause {
                            release_immediately: false,
                        });
                    }
                    SystemMediaTransportControlsButton::Stop => {
                        let _ = eng.send(EngineCommand::Stop);
                    }
                    SystemMediaTransportControlsButton::Next => {
                        let _ = eng.send(EngineCommand::Next);
                    }
                    SystemMediaTransportControlsButton::Previous => {
                        let _ = eng.send(EngineCommand::Previous);
                    }
                    _ => {}
                }
            }
            Ok(())
        });

        if let Ok(token) = controls.ButtonPressed(&handler) {
            _button_token = token;
        }
    }

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if !ret.as_bool() {
            break;
        }
        if msg.message == WM_APP_SMTC_SYNC {
            if let Some(controls) = smtc.as_ref() {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    apply_smtc_command(controls, cmd);
                }
            } else {
                while cmd_rx.try_recv().is_ok() {}
            }
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    hwnd_raw.store(0, Ordering::Release);
}

fn apply_smtc_command(controls: &SystemMediaTransportControls, cmd: SmtcCmd) {
    match cmd {
        SmtcCmd::State(state) => {
            let status = match state {
                PlaybackState::Playing => MediaPlaybackStatus::Playing,
                PlaybackState::PausedLocked | PlaybackState::PausedReleased => {
                    MediaPlaybackStatus::Paused
                }
                PlaybackState::Loading | PlaybackState::Reconfiguring => {
                    MediaPlaybackStatus::Changing
                }
                PlaybackState::Stopped | PlaybackState::DeviceLost | PlaybackState::Error => {
                    MediaPlaybackStatus::Stopped
                }
            };
            let _ = controls.SetPlaybackStatus(status);
        }
        SmtcCmd::Meta(meta) => {
            if let Ok(updater) = controls.DisplayUpdater() {
                let _ = updater.SetType(MediaPlaybackType::Music);
                if let Ok(music) = updater.MusicProperties() {
                    let _ = music.SetTitle(&HSTRING::from(&meta.title));
                    let _ = music.SetArtist(&HSTRING::from(&meta.artist));
                    let _ = music.SetAlbumTitle(&HSTRING::from(&meta.album));
                }
                let _ = updater.Update();
            }
        }
    }
}

/// Show an existing `"main"` window or recreate its WebView2 host cleanly after Pure Audio Mode.
pub fn show_or_recreate_main_window(
    app: &AppHandle,
    window_visible: &Arc<AtomicBool>,
) -> Result<(), String> {
    window_visible.store(true, Ordering::SeqCst);
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        return Ok(());
    }

    let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("bitperfect")
        .inner_size(1160.0, 760.0)
        .min_inner_size(900.0, 580.0)
        .resizable(true)
        .build()
        .map_err(|e| e.to_string())?;
    let _ = win.set_focus();
    Ok(())
}

/// Hide or destroy WebView2 `"main"` window cleanly to enter Tray / Pure Audio Mode.
pub fn hide_or_destroy_main_window(
    app: &AppHandle,
    destroy_webview: bool,
    window_visible: &Arc<AtomicBool>,
) {
    window_visible.store(false, Ordering::SeqCst);
    if let Some(win) = app.get_webview_window("main") {
        if destroy_webview {
            let _ = win.destroy();
        } else {
            let _ = win.hide();
        }
    }
}

/// Open a native Windows folder selection dialog on a dedicated COM STA thread.
pub fn pick_music_folder_dialog() -> Option<PathBuf> {
    let handle = thread::Builder::new()
        .name("bp-folder-dialog".to_owned())
        .spawn(|| unsafe { run_file_open_dialog(true).into_iter().next() })
        .ok()?;
    handle.join().ok().flatten()
}

/// Open a native Windows multi-file audio picker (`flac`, `wav`, `cue`, etc.) on an STA thread.
pub fn pick_audio_files_dialog() -> Vec<PathBuf> {
    let Ok(handle) = thread::Builder::new()
        .name("bp-file-dialog".to_owned())
        .spawn(|| unsafe { run_file_open_dialog(false) })
    else {
        return Vec::new();
    };
    handle.join().unwrap_or_default()
}

unsafe fn run_file_open_dialog(pick_folder: bool) -> Vec<PathBuf> {
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let needs_uninit = hr.is_ok();
    let result = unsafe { run_file_open_dialog_inner(pick_folder) };
    if needs_uninit {
        unsafe { CoUninitialize() };
    }
    result
}

unsafe fn run_file_open_dialog_inner(pick_folder: bool) -> Vec<PathBuf> {
    let dialog_res: windows_core::Result<IFileOpenDialog> =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL) };
    let Ok(dialog) = dialog_res else {
        return Vec::new();
    };

    let opts_res = unsafe { dialog.GetOptions() };
    let Ok(mut opts) = opts_res else {
        return Vec::new();
    };
    opts |= FOS_FORCEFILESYSTEM;
    if pick_folder {
        opts |= FOS_PICKFOLDERS;
        let _ = unsafe { dialog.SetTitle(w!("Add Music Library Folder")) };
    } else {
        opts |= FOS_ALLOWMULTISELECT;
        let _ = unsafe { dialog.SetTitle(w!("Select Audio Files or CUE Sheets")) };
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: w!("Audio, DSD & CUE Files"),
                pszSpec: w!(
                    "*.flac;*.wav;*.aif;*.aiff;*.m4a;*.alac;*.mp3;*.ogg;*.opus;*.wv;*.dsf;*.dff;*.cue"
                ),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("All Files"),
                pszSpec: w!("*.*"),
            },
        ];
        let _ = unsafe { dialog.SetFileTypes(&filters) };
    }
    if unsafe { dialog.SetOptions(opts) }.is_err() {
        return Vec::new();
    }
    if unsafe { dialog.Show(None) }.is_err() {
        return Vec::new();
    }

    let mut out = Vec::new();
    if let Ok(items) = unsafe { dialog.GetResults() } {
        if let Ok(count) = unsafe { items.GetCount() } {
            for idx in 0..count {
                if let Ok(item) = unsafe { items.GetItemAt(idx) }
                    && let Some(p) = shell_item_to_path(&item)
                {
                    out.push(p);
                }
            }
        }
    } else if let Ok(item) = unsafe { dialog.GetResult() }
        && let Some(p) = shell_item_to_path(&item)
    {
        out.push(p);
    }
    out
}

fn shell_item_to_path(item: &IShellItem) -> Option<PathBuf> {
    let raw: PWSTR = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH).ok()? };
    if raw.is_null() {
        return None;
    }
    let path_str = unsafe { raw.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(raw.0 as *const std::ffi::c_void)) };
    path_str.map(PathBuf::from)
}

#[allow(dead_code)]
fn _pcwstr_unused(_: PCWSTR, _: &IShellItemArray) {}
