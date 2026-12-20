//! Thin Tauri v2 desktop host for `bitperfect` (zero audio processing in WebView2/Tokio).

mod commands;
mod state;
mod telemetry;
mod win32;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bp_engine::output::CompositeAudioOutput;
use bp_engine::output::wasapi::WasapiOutput;
use bp_engine::output::wasapi::watcher::WasapiDeviceWatcher;
use bp_engine::{AudioEngine, AudioOutput, EngineCommand};
use bp_library::LibraryManager;
use crossbeam_channel::unbounded;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, DragDropEvent, Emitter, Manager, WindowEvent};

use crate::commands::{build_queue_items_from_paths, enqueue_and_play};
use crate::state::{AppSettings, DesktopState, resolve_app_data_dir};
use crate::telemetry::spawn_telemetry_loop;
use crate::win32::{
    PowerLock, SmtcController, hide_or_destroy_main_window, show_or_recreate_main_window,
};

/// Construct the unified desktop audio output router spanning Windows WASAPI and ASIO drivers.
#[must_use]
pub fn build_desktop_audio_output() -> CompositeAudioOutput {
    #[allow(unused_mut)]
    let mut backends: Vec<Box<dyn AudioOutput>> = vec![Box::new(WasapiOutput::new())];
    #[cfg(all(windows, feature = "asio"))]
    backends.push(Box::new(bp_output_asio::AsioOutput::new()));
    CompositeAudioOutput::new(backends)
}

/// Initialize `bp-engine`, `bp-library`, Windows SMTC/tray, custom `art:` protocol, and Tauri IPC.
pub fn run() {
    let builder = tauri::Builder::default()
        .register_uri_scheme_protocol("art", |ctx, req| {
            let app = ctx.app_handle();
            let state = app.state::<Arc<DesktopState>>();
            let raw_hash = req.uri().path().trim_matches('/');
            if !is_valid_sha256_hex(raw_hash) {
                return tauri::http::Response::builder()
                    .status(400)
                    .body(Vec::new())
                    .unwrap_or_default();
            }
            if let Ok(Some((path, mime))) = state
                .library
                .art_cache()
                .resolve_art_path(state.library.db(), raw_hash)
                && let Ok(bytes) = std::fs::read(&path)
                && let Ok(resp) = tauri::http::Response::builder()
                    .status(200)
                    .header("Content-Type", mime)
                    .header("Cache-Control", "public, max-age=31536000, immutable")
                    .body(bytes)
            {
                return resp;
            }
            tauri::http::Response::builder()
                .status(404)
                .body(Vec::new())
                .unwrap_or_default()
        })
        .setup(|app| {
            let data_dir = resolve_app_data_dir();
            let settings_path = data_dir.join("settings.json");
            let settings = AppSettings::load_or_default(&settings_path);
            let engine_config = settings.to_engine_config();
            let initial_device_id = settings.selected_device_id.clone();

            let (raw_dev_tx, raw_dev_rx) = unbounded();
            let (eng_dev_tx, eng_dev_rx) = unbounded();
            let _device_watcher = Box::leak(Box::new(WasapiDeviceWatcher::start(raw_dev_tx)));

            let devices_dirty = Arc::new(AtomicBool::new(false));
            let devices_dirty_bridge = Arc::clone(&devices_dirty);
            let _ = std::thread::Builder::new()
                .name("bp-dev-bridge".to_owned())
                .spawn(move || {
                    while let Ok(ev) = raw_dev_rx.recv() {
                        devices_dirty_bridge.store(true, Ordering::Release);
                        if eng_dev_tx.send(ev).is_err() {
                            break;
                        }
                    }
                });

            let engine = AudioEngine::start(
                Box::new(build_desktop_audio_output()),
                eng_dev_rx,
                engine_config.clone(),
            );
            let engine_handle = engine.handle();
            if let Some(dev_id) = initial_device_id {
                let _ = engine_handle.send(EngineCommand::SelectDevice {
                    device_id: Some(dev_id),
                    policy: engine_config.output_policy,
                });
            }

            let app_progress = app.handle().clone();
            let progress_cb = Arc::new(move |prog: &bp_library::ScanProgress| {
                let state = app_progress.state::<Arc<DesktopState>>();
                if state.window_visible.load(Ordering::Acquire) {
                    let _ = app_progress.emit("bp://scan-progress", prog);
                }
            });

            let app_change = app.handle().clone();
            let change_cb = Arc::new(move || {
                let state = app_change.state::<Arc<DesktopState>>();
                if state.window_visible.load(Ordering::Acquire) {
                    let _ = app_change.emit("bp://library-updated", ());
                }
            });

            let db_path = data_dir.join("library.db");
            let art_dir = data_dir.join("art_cache");
            let library =
                LibraryManager::open(&db_path, &art_dir, Some(progress_cb), Some(change_cb))
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;

            let smtc = SmtcController::start(engine_handle.clone());
            let power_lock = Arc::new(PowerLock::new());

            let shared_state = Arc::new(DesktopState {
                settings_path,
                engine_handle,
                _engine: Mutex::new(engine),
                library,
                settings: Mutex::new(settings),
                queue_items: Mutex::new(Vec::new()),
                original_queue_items: Mutex::new(Vec::new()),
                shuffle_enabled: AtomicBool::new(false),
                next_queue_uid: AtomicU64::new(1),
                window_visible: Arc::new(AtomicBool::new(true)),
                devices_dirty,
                quit_requested: Arc::new(AtomicBool::new(false)),
                smtc,
                power_lock,
                telemetry_channel: Mutex::new(None),
            });
            app.manage(shared_state);

            setup_tray(app.handle())?;
            let _ = spawn_telemetry_loop(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            let app = window.app_handle().clone();
            let state = app.state::<Arc<DesktopState>>();

            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    if !state.quit_requested.load(Ordering::Acquire) {
                        api.prevent_close();
                        let pure_audio = state
                            .settings
                            .lock()
                            .map(|s| s.pure_audio_mode)
                            .unwrap_or(false);
                        if pure_audio && let Ok(mut g) = state.telemetry_channel.lock() {
                            *g = None;
                        }
                        hide_or_destroy_main_window(&app, pure_audio, &state.window_visible);
                    }
                }
                WindowEvent::Destroyed => {
                    state.window_visible.store(false, Ordering::SeqCst);
                    if let Ok(mut g) = state.telemetry_channel.lock() {
                        *g = None;
                    }
                }
                WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) => {
                    if let Ok(items) = build_queue_items_from_paths(&state, paths)
                        && !items.is_empty()
                    {
                        let _ = enqueue_and_play(&app, &state, items, 0);
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::subscribe_telemetry,
            commands::get_snapshot,
            commands::play_queue_tracks,
            commands::shuffle_play_tracks,
            commands::set_shuffle,
            commands::play_file_paths,
            commands::toggle_play_pause,
            commands::pause_playback,
            commands::stop_playback,
            commands::seek_seconds,
            commands::next_track,
            commands::prev_track,
            commands::get_queue,
            commands::play_queue_index,
            commands::remove_queue_index,
            commands::clear_queue,
            commands::list_audio_devices,
            commands::set_audio_device,
            commands::set_hardware_volume_db,
            commands::get_settings,
            commands::update_settings,
            commands::get_library_snapshot,
            commands::pick_and_add_music_folder,
            commands::pick_and_play_files,
            commands::add_library_root,
            commands::remove_library_root,
            commands::trigger_library_scan,
            commands::list_albums,
            commands::list_artists,
            commands::list_album_tracks,
            commands::list_artist_tracks,
            commands::list_all_tracks,
            commands::list_folder,
            commands::search_library,
            commands::list_scan_errors,
            commands::clear_scan_errors,
            commands::list_playlists,
            commands::create_playlist,
            commands::rename_playlist,
            commands::delete_playlist,
            commands::get_playlist_tracks,
            commands::add_tracks_to_playlist,
            commands::remove_playlist_item,
            commands::reorder_playlist,
            commands::enter_pure_audio_tray,
            commands::set_window_visibility,
        ]);

    if let Err(err) = builder.run(tauri::generate_context!()) {
        eprintln!("failed to run bitperfect desktop host: {err}");
    }
}

fn setup_tray(app: &AppHandle) -> Result<(), tauri::Error> {
    let show_item = MenuItem::with_id(app, "tray_show", "Show bitperfect", true, None::<&str>)?;
    let play_pause_item =
        MenuItem::with_id(app, "tray_play_pause", "Play / Pause", true, None::<&str>)?;
    let next_item = MenuItem::with_id(app, "tray_next", "Next Track", true, None::<&str>)?;
    let prev_item = MenuItem::with_id(app, "tray_prev", "Previous Track", true, None::<&str>)?;
    let pure_item = MenuItem::with_id(
        app,
        "tray_pure",
        "Pure Audio Mode (Destroy UI)",
        true,
        None::<&str>,
    )?;
    let quit_item = MenuItem::with_id(app, "tray_quit", "Quit", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &show_item,
            &play_pause_item,
            &next_item,
            &prev_item,
            &pure_item,
            &quit_item,
        ],
    )?;

    let mut tray = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("bitperfect — Audiophile WASAPI Exclusive Player")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let state = app.state::<Arc<DesktopState>>();
            match event.id().as_ref() {
                "tray_show" => {
                    let _ = show_or_recreate_main_window(app, &state.window_visible);
                }
                "tray_play_pause" => {
                    let snap = state.engine_handle.snapshot();
                    let cmd = match snap.state {
                        bp_engine::PlaybackState::Playing => EngineCommand::Pause {
                            release_immediately: false,
                        },
                        bp_engine::PlaybackState::PausedLocked
                        | bp_engine::PlaybackState::PausedReleased => EngineCommand::Resume,
                        _ => EngineCommand::Play,
                    };
                    let _ = state.engine_handle.send(cmd);
                }
                "tray_next" => {
                    let _ = state.engine_handle.send(EngineCommand::Next);
                }
                "tray_prev" => {
                    let _ = state.engine_handle.send(EngineCommand::Previous);
                }
                "tray_pure" => {
                    if let Ok(mut g) = state.telemetry_channel.lock() {
                        *g = None;
                    }
                    hide_or_destroy_main_window(app, true, &state.window_visible);
                }
                "tray_quit" => {
                    state.quit_requested.store(true, Ordering::SeqCst);
                    let _ = state.engine_handle.send(EngineCommand::Shutdown);
                    app.exit(0);
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let app = tray.app_handle();
                let state = app.state::<Arc<DesktopState>>();
                let _ = show_or_recreate_main_window(app, &state.window_visible);
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        tray = tray.icon(icon);
    }

    tray.build(app)?;
    Ok(())
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
