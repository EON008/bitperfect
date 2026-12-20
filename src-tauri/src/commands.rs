//! Minimal Tauri v2 IPC command surface delegating playback to `bp-engine` and metadata to `bp-library`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use bp_engine::{
    AudioDeviceInfo, AudioOutput, EngineCommand, OutputModePreference, PlaybackSnapshot, UiError,
};
use bp_library::art::ArtCache;
use bp_library::cue::{cd_frames_to_pcm_frames, parse_cue_file};
use bp_library::models::{
    AlbumSummary, ArtistSummary, FolderListing, LibraryRootRow, LibrarySnapshot, PlaylistSummary,
    PlaylistTrackRow, ScanErrorRow, TrackRow,
};
use bp_library::tags::{
    is_cue_extension, is_supported_audio_extension, normalize_path_str, probe_audio_file,
};
use tauri::{AppHandle, Emitter, State, ipc::Channel};

use crate::state::{
    AppSettings, DesktopState, QueueItemView, QueueSnapshot, shuffle_items_keeping_first,
};
use crate::win32::{
    hide_or_destroy_main_window, pick_audio_files_dialog, pick_music_folder_dialog,
};

type CmdResult<T> = Result<T, UiError>;

fn ui_err(code: &str, msg: impl Into<String>) -> UiError {
    UiError {
        code: code.to_owned(),
        message: msg.into(),
        hint: None,
    }
}

#[tauri::command]
pub fn subscribe_telemetry(
    state: State<'_, Arc<DesktopState>>,
    channel: Channel<PlaybackSnapshot>,
) -> CmdResult<PlaybackSnapshot> {
    state.window_visible.store(true, Ordering::SeqCst);
    let snap = state.engine_handle.snapshot();
    if let Ok(mut guard) = state.telemetry_channel.lock() {
        *guard = Some(channel);
    }
    Ok(snap)
}

#[tauri::command]
pub fn get_snapshot(state: State<'_, Arc<DesktopState>>) -> PlaybackSnapshot {
    state.engine_handle.snapshot()
}

#[tauri::command]
pub fn play_queue_tracks(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    track_ids: Vec<i64>,
    start_index: usize,
) -> CmdResult<QueueSnapshot> {
    let items = build_queue_items_from_track_ids(&state, &track_ids)?;
    enqueue_and_play(&app, &state, items, start_index)
}

#[tauri::command]
pub fn shuffle_play_tracks(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    track_ids: Vec<i64>,
) -> CmdResult<QueueSnapshot> {
    let items = build_queue_items_from_track_ids(&state, &track_ids)?;
    if items.is_empty() {
        return Err(ui_err(
            "QUEUE_EMPTY",
            "No playable audio tracks were found.",
        ));
    }
    state.shuffle_enabled.store(true, Ordering::SeqCst);
    let seed = state.next_shuffle_seed();
    let mut shuffled = items.clone();
    shuffle_items_keeping_first(&mut shuffled, None, seed);
    let track_refs: Vec<_> = shuffled.iter().map(QueueItemView::to_track_ref).collect();

    if let Ok(mut orig) = state.original_queue_items.lock() {
        *orig = items;
    }
    if let Ok(mut q) = state.queue_items.lock() {
        *q = shuffled.clone();
    }

    state
        .engine_handle
        .send(EngineCommand::SetQueue {
            tracks: track_refs,
            start_index: 0,
        })
        .map_err(|e| e.to_ui_error())?;
    state
        .engine_handle
        .send(EngineCommand::Play)
        .map_err(|e| e.to_ui_error())?;

    let snapshot = QueueSnapshot {
        items: shuffled,
        current_index: Some(0),
        shuffle_enabled: true,
    };
    let _ = app.emit("bp://queue-updated", &snapshot);
    Ok(snapshot)
}

fn build_queue_items_from_track_ids(
    state: &DesktopState,
    track_ids: &[i64],
) -> CmdResult<Vec<QueueItemView>> {
    let mut items = Vec::with_capacity(track_ids.len());
    for &tid in track_ids {
        let row = state
            .library
            .db()
            .get_track_by_id(tid)
            .map_err(|e| e.to_ui_error())?
            .ok_or_else(|| ui_err("LIB_NOT_FOUND", format!("Track {tid} not found")))?;
        let uid = state.alloc_queue_uid();
        items.push(QueueItemView::from_track_row(uid, &row));
    }
    Ok(items)
}

#[tauri::command]
pub fn play_file_paths(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    paths: Vec<String>,
) -> CmdResult<QueueSnapshot> {
    let path_bufs: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let items = build_queue_items_from_paths(&state, &path_bufs)?;
    enqueue_and_play(&app, &state, items, 0)
}

pub fn enqueue_and_play(
    app: &AppHandle,
    state: &DesktopState,
    items: Vec<QueueItemView>,
    start_index: usize,
) -> CmdResult<QueueSnapshot> {
    if items.is_empty() {
        return Err(ui_err(
            "QUEUE_EMPTY",
            "No playable audio tracks were found.",
        ));
    }
    let clamped_idx = start_index.min(items.len() - 1);
    let shuffle_enabled = state.shuffle_enabled.load(Ordering::SeqCst);

    if let Ok(mut orig) = state.original_queue_items.lock() {
        *orig = items.clone();
    }

    let (active_items, effective_start) = if shuffle_enabled && items.len() > 1 {
        let mut shuffled = items;
        let seed = state.next_shuffle_seed();
        shuffle_items_keeping_first(&mut shuffled, Some(clamped_idx), seed);
        (shuffled, 0)
    } else {
        (items, clamped_idx)
    };

    let track_refs: Vec<_> = active_items
        .iter()
        .map(QueueItemView::to_track_ref)
        .collect();

    if let Ok(mut q) = state.queue_items.lock() {
        *q = active_items.clone();
    }

    state
        .engine_handle
        .send(EngineCommand::SetQueue {
            tracks: track_refs,
            start_index: effective_start,
        })
        .map_err(|e| e.to_ui_error())?;
    state
        .engine_handle
        .send(EngineCommand::Play)
        .map_err(|e| e.to_ui_error())?;

    let snapshot = QueueSnapshot {
        items: active_items,
        current_index: Some(effective_start),
        shuffle_enabled,
    };
    let _ = app.emit("bp://queue-updated", &snapshot);
    Ok(snapshot)
}

#[tauri::command]
pub fn set_shuffle(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    enabled: bool,
) -> CmdResult<QueueSnapshot> {
    state.shuffle_enabled.store(enabled, Ordering::SeqCst);

    let current_items = state
        .queue_items
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if current_items.is_empty() {
        let snap = QueueSnapshot {
            items: Vec::new(),
            current_index: None,
            shuffle_enabled: enabled,
        };
        let _ = app.emit("bp://queue-updated", &snap);
        return Ok(snap);
    }

    let eng = state.engine_handle.snapshot();
    let active_uid = eng.active_track_id.or_else(|| {
        eng.queue_index
            .and_then(|idx| current_items.get(idx).map(|it| it.uid))
    });
    let active_cur_idx = active_uid
        .and_then(|uid| current_items.iter().position(|it| it.uid == uid))
        .or_else(|| eng.queue_index.filter(|&i| i < current_items.len()));

    let (next_items, next_index) = if enabled {
        let mut shuffled = current_items;
        let seed = state.next_shuffle_seed();
        shuffle_items_keeping_first(&mut shuffled, active_cur_idx, seed);
        let idx = if active_cur_idx.is_some() {
            Some(0)
        } else {
            eng.queue_index.map(|i| i.min(shuffled.len() - 1))
        };
        (shuffled, idx)
    } else {
        let orig = state
            .original_queue_items
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let restored = if orig.is_empty() { current_items } else { orig };
        let idx = active_uid
            .and_then(|uid| restored.iter().position(|it| it.uid == uid))
            .or_else(|| eng.queue_index.map(|i| i.min(restored.len() - 1)));
        (restored, idx)
    };

    if let Ok(mut q) = state.queue_items.lock() {
        *q = next_items.clone();
    }

    let track_refs: Vec<_> = next_items.iter().map(QueueItemView::to_track_ref).collect();
    let target_idx = next_index.unwrap_or(0);
    let is_active_session = !matches!(
        eng.state,
        bp_engine::PlaybackState::Stopped | bp_engine::PlaybackState::Error
    );
    if is_active_session {
        state
            .engine_handle
            .send(EngineCommand::UpdateQueueOrder {
                tracks: track_refs,
                current_index: target_idx,
            })
            .map_err(|e| e.to_ui_error())?;
    } else {
        state
            .engine_handle
            .send(EngineCommand::SetQueue {
                tracks: track_refs,
                start_index: target_idx,
            })
            .map_err(|e| e.to_ui_error())?;
    }

    let snap = QueueSnapshot {
        items: next_items,
        current_index: next_index,
        shuffle_enabled: enabled,
    };
    let _ = app.emit("bp://queue-updated", &snap);
    Ok(snap)
}

#[tauri::command]
pub fn toggle_play_pause(state: State<'_, Arc<DesktopState>>) -> CmdResult<()> {
    let snap = state.engine_handle.snapshot();
    let cmd = match snap.state {
        bp_engine::PlaybackState::Playing => EngineCommand::Pause {
            release_immediately: false,
        },
        bp_engine::PlaybackState::PausedLocked | bp_engine::PlaybackState::PausedReleased => {
            EngineCommand::Resume
        }
        _ => EngineCommand::Play,
    };
    state.engine_handle.send(cmd).map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn pause_playback(
    state: State<'_, Arc<DesktopState>>,
    release_immediately: bool,
) -> CmdResult<()> {
    state
        .engine_handle
        .send(EngineCommand::Pause {
            release_immediately,
        })
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn stop_playback(state: State<'_, Arc<DesktopState>>) -> CmdResult<()> {
    state
        .engine_handle
        .send(EngineCommand::Stop)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn seek_seconds(state: State<'_, Arc<DesktopState>>, seconds: f64) -> CmdResult<()> {
    let snap = state.engine_handle.snapshot();
    let sample_rate = snap
        .signal_path
        .as_ref()
        .map(|s| s.source_spec.sample_rate)
        .unwrap_or(44_100);
    let safe_secs = if seconds.is_finite() {
        seconds.max(0.0)
    } else {
        0.0
    };
    let target_frame = (safe_secs * f64::from(sample_rate)).round() as u64;
    state
        .engine_handle
        .send(EngineCommand::Seek { target_frame })
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn next_track(state: State<'_, Arc<DesktopState>>) -> CmdResult<()> {
    state
        .engine_handle
        .send(EngineCommand::Next)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn prev_track(state: State<'_, Arc<DesktopState>>) -> CmdResult<()> {
    state
        .engine_handle
        .send(EngineCommand::Previous)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn get_queue(state: State<'_, Arc<DesktopState>>) -> QueueSnapshot {
    let items = state
        .queue_items
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let snap = state.engine_handle.snapshot();
    QueueSnapshot {
        items,
        current_index: snap.queue_index,
        shuffle_enabled: state.shuffle_enabled.load(Ordering::SeqCst),
    }
}

#[tauri::command]
pub fn play_queue_index(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    index: usize,
) -> CmdResult<QueueSnapshot> {
    let items = state
        .queue_items
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if items.is_empty() {
        return Err(ui_err(
            "QUEUE_EMPTY",
            "No playable audio tracks were found.",
        ));
    }
    let clamped_idx = index.min(items.len() - 1);
    let track_refs: Vec<_> = items.iter().map(QueueItemView::to_track_ref).collect();
    state
        .engine_handle
        .send(EngineCommand::SetQueue {
            tracks: track_refs,
            start_index: clamped_idx,
        })
        .map_err(|e| e.to_ui_error())?;
    state
        .engine_handle
        .send(EngineCommand::Play)
        .map_err(|e| e.to_ui_error())?;

    let snapshot = QueueSnapshot {
        items,
        current_index: Some(clamped_idx),
        shuffle_enabled: state.shuffle_enabled.load(Ordering::SeqCst),
    };
    let _ = app.emit("bp://queue-updated", &snapshot);
    Ok(snapshot)
}

#[tauri::command]
pub fn remove_queue_index(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    index: usize,
) -> CmdResult<QueueSnapshot> {
    let shuffle_enabled = state.shuffle_enabled.load(Ordering::SeqCst);
    let mut items = state
        .queue_items
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if index >= items.len() {
        return Err(ui_err("QUEUE_INDEX", "Queue index out of bounds"));
    }
    let removed = items.remove(index);
    if let Ok(mut orig) = state.original_queue_items.lock() {
        orig.retain(|it| it.uid != removed.uid);
    }
    if items.is_empty() {
        if let Ok(mut g) = state.queue_items.lock() {
            g.clear();
        }
        if let Ok(mut orig) = state.original_queue_items.lock() {
            orig.clear();
        }
        let _ = state.engine_handle.send(EngineCommand::Stop);
        let snap = QueueSnapshot {
            items: Vec::new(),
            current_index: None,
            shuffle_enabled,
        };
        let _ = app.emit("bp://queue-updated", &snap);
        return Ok(snap);
    }

    let snap = state.engine_handle.snapshot();
    let current_idx = snap.queue_index.unwrap_or(0);
    if let Ok(mut g) = state.queue_items.lock() {
        *g = items.clone();
    }
    if current_idx == index {
        let next_start = index.min(items.len() - 1);
        let track_refs: Vec<_> = items.iter().map(QueueItemView::to_track_ref).collect();
        state
            .engine_handle
            .send(EngineCommand::SetQueue {
                tracks: track_refs,
                start_index: next_start,
            })
            .map_err(|e| e.to_ui_error())?;
        if matches!(snap.state, bp_engine::PlaybackState::Playing) {
            state
                .engine_handle
                .send(EngineCommand::Play)
                .map_err(|e| e.to_ui_error())?;
        }
        let res = QueueSnapshot {
            items,
            current_index: Some(next_start),
            shuffle_enabled,
        };
        let _ = app.emit("bp://queue-updated", &res);
        return Ok(res);
    }
    let adjusted = if index < current_idx {
        current_idx.saturating_sub(1)
    } else {
        current_idx
    };
    let track_refs: Vec<_> = items.iter().map(QueueItemView::to_track_ref).collect();
    let is_active_session = !matches!(
        snap.state,
        bp_engine::PlaybackState::Stopped | bp_engine::PlaybackState::Error
    );
    if is_active_session {
        let _ = state.engine_handle.send(EngineCommand::UpdateQueueOrder {
            tracks: track_refs,
            current_index: adjusted,
        });
    } else {
        let _ = state.engine_handle.send(EngineCommand::SetQueue {
            tracks: track_refs,
            start_index: adjusted,
        });
    }
    let res = QueueSnapshot {
        items,
        current_index: Some(adjusted),
        shuffle_enabled,
    };
    let _ = app.emit("bp://queue-updated", &res);
    Ok(res)
}

#[tauri::command]
pub fn clear_queue(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
) -> CmdResult<QueueSnapshot> {
    if let Ok(mut g) = state.queue_items.lock() {
        g.clear();
    }
    if let Ok(mut orig) = state.original_queue_items.lock() {
        orig.clear();
    }
    let _ = state.engine_handle.send(EngineCommand::Stop);
    let snap = QueueSnapshot {
        items: Vec::new(),
        current_index: None,
        shuffle_enabled: state.shuffle_enabled.load(Ordering::SeqCst),
    };
    let _ = app.emit("bp://queue-updated", &snap);
    Ok(snap)
}

#[tauri::command]
pub fn list_audio_devices() -> CmdResult<Vec<AudioDeviceInfo>> {
    crate::build_desktop_audio_output()
        .enumerate_devices()
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn set_audio_device(
    state: State<'_, Arc<DesktopState>>,
    device_id: Option<String>,
) -> CmdResult<AppSettings> {
    let updated = {
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| ui_err("STATE_LOCK", "Settings mutex poisoned"))?;
        settings.selected_device_id = device_id.clone();
        let _ = settings.save_atomic(&state.settings_path);
        settings.clone()
    };
    state
        .engine_handle
        .send(EngineCommand::SelectDevice {
            device_id,
            policy: updated.to_engine_config().output_policy,
        })
        .map_err(|e| e.to_ui_error())?;
    Ok(updated)
}

#[tauri::command]
pub fn set_hardware_volume_db(
    state: State<'_, Arc<DesktopState>>,
    db: f32,
) -> CmdResult<AppSettings> {
    let clamped = if db.is_finite() {
        db.clamp(-96.0, 0.0)
    } else {
        0.0
    };
    let updated = {
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| ui_err("STATE_LOCK", "Settings mutex poisoned"))?;
        settings.hardware_volume_db = clamped;
        settings.output_policy.hardware_volume_db = clamped;
        let _ = settings.save_atomic(&state.settings_path);
        settings.clone()
    };
    state
        .engine_handle
        .send(EngineCommand::SetHardwareVolumeDb(clamped))
        .map_err(|e| e.to_ui_error())?;
    Ok(updated)
}

#[tauri::command]
pub fn get_settings(state: State<'_, Arc<DesktopState>>) -> CmdResult<AppSettings> {
    state
        .settings
        .lock()
        .map(|g| g.clone())
        .map_err(|_| ui_err("STATE_LOCK", "Settings mutex poisoned"))
}

#[tauri::command]
pub fn update_settings(
    state: State<'_, Arc<DesktopState>>,
    mut new_settings: AppSettings,
) -> CmdResult<AppSettings> {
    new_settings.settings_version = crate::state::CURRENT_SETTINGS_VERSION;
    if new_settings.output_policy.mode != OutputModePreference::SharedFallback {
        // Explicit policy invariant: SharedFallback requires explicit user opt-in.
        if !new_settings.output_policy.allow_shared_fallback {
            new_settings.output_policy.allow_shared_fallback = false;
        }
    }
    let prev_device = state
        .settings
        .lock()
        .ok()
        .and_then(|s| s.selected_device_id.clone());

    let engine_cfg = new_settings.to_engine_config();
    {
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| ui_err("STATE_LOCK", "Settings mutex poisoned"))?;
        *settings = new_settings.clone();
        settings
            .save_atomic(&state.settings_path)
            .map_err(|e| ui_err("SETTINGS_SAVE", e))?;
    }

    state
        .engine_handle
        .send(EngineCommand::SetConfig(engine_cfg.clone()))
        .map_err(|e| e.to_ui_error())?;

    if new_settings.selected_device_id != prev_device {
        state
            .engine_handle
            .send(EngineCommand::SelectDevice {
                device_id: new_settings.selected_device_id.clone(),
                policy: engine_cfg.output_policy,
            })
            .map_err(|e| e.to_ui_error())?;
    }

    Ok(new_settings)
}

#[tauri::command]
pub fn get_library_snapshot(state: State<'_, Arc<DesktopState>>) -> CmdResult<LibrarySnapshot> {
    state.library.snapshot().map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn pick_and_add_music_folder(
    state: State<'_, Arc<DesktopState>>,
) -> CmdResult<Option<LibraryRootRow>> {
    let Some(folder) = pick_music_folder_dialog() else {
        return Ok(None);
    };
    let root = state
        .library
        .add_root_and_scan(&folder)
        .map_err(|e| e.to_ui_error())?;
    Ok(Some(root))
}

#[tauri::command]
pub fn pick_and_play_files(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
) -> CmdResult<Option<QueueSnapshot>> {
    let picked = pick_audio_files_dialog();
    if picked.is_empty() {
        return Ok(None);
    }
    let items = build_queue_items_from_paths(&state, &picked)?;
    let snap = enqueue_and_play(&app, &state, items, 0)?;
    Ok(Some(snap))
}

#[tauri::command]
pub fn add_library_root(
    state: State<'_, Arc<DesktopState>>,
    path: String,
) -> CmdResult<LibraryRootRow> {
    state
        .library
        .add_root_and_scan(Path::new(&path))
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn remove_library_root(state: State<'_, Arc<DesktopState>>, root_id: i64) -> CmdResult<()> {
    state
        .library
        .remove_root(root_id)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn trigger_library_scan(state: State<'_, Arc<DesktopState>>, force: bool) -> CmdResult<()> {
    state
        .library
        .scanner()
        .trigger_scan_all(force)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn list_albums(
    state: State<'_, Arc<DesktopState>>,
    artist_id: Option<i64>,
) -> CmdResult<Vec<AlbumSummary>> {
    state
        .library
        .db()
        .list_albums(artist_id)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn list_artists(state: State<'_, Arc<DesktopState>>) -> CmdResult<Vec<ArtistSummary>> {
    state
        .library
        .db()
        .list_artists()
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn list_album_tracks(
    state: State<'_, Arc<DesktopState>>,
    album_id: i64,
) -> CmdResult<Vec<TrackRow>> {
    state
        .library
        .db()
        .list_tracks_for_album(album_id)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn list_artist_tracks(
    state: State<'_, Arc<DesktopState>>,
    artist_id: i64,
) -> CmdResult<Vec<TrackRow>> {
    state
        .library
        .db()
        .list_tracks_for_artist(artist_id)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn list_all_tracks(
    state: State<'_, Arc<DesktopState>>,
    limit: usize,
    offset: usize,
) -> CmdResult<Vec<TrackRow>> {
    state
        .library
        .db()
        .list_all_tracks(limit, offset)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn list_folder(
    state: State<'_, Arc<DesktopState>>,
    folder_path: Option<String>,
) -> CmdResult<FolderListing> {
    state
        .library
        .db()
        .list_folder(folder_path.as_deref())
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn search_library(
    state: State<'_, Arc<DesktopState>>,
    query: String,
    limit: usize,
) -> CmdResult<Vec<TrackRow>> {
    state
        .library
        .db()
        .search_tracks(&query, limit)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn list_scan_errors(state: State<'_, Arc<DesktopState>>) -> CmdResult<Vec<ScanErrorRow>> {
    state
        .library
        .db()
        .list_scan_errors()
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn clear_scan_errors(state: State<'_, Arc<DesktopState>>) -> CmdResult<()> {
    state
        .library
        .db()
        .clear_scan_errors()
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn list_playlists(state: State<'_, Arc<DesktopState>>) -> CmdResult<Vec<PlaylistSummary>> {
    state
        .library
        .db()
        .list_playlists()
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn create_playlist(
    state: State<'_, Arc<DesktopState>>,
    name: String,
) -> CmdResult<PlaylistSummary> {
    state
        .library
        .db()
        .create_playlist(&name)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn rename_playlist(
    state: State<'_, Arc<DesktopState>>,
    playlist_id: i64,
    new_name: String,
) -> CmdResult<()> {
    state
        .library
        .db()
        .rename_playlist(playlist_id, &new_name)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn delete_playlist(state: State<'_, Arc<DesktopState>>, playlist_id: i64) -> CmdResult<()> {
    state
        .library
        .db()
        .delete_playlist(playlist_id)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn get_playlist_tracks(
    state: State<'_, Arc<DesktopState>>,
    playlist_id: i64,
) -> CmdResult<Vec<PlaylistTrackRow>> {
    state
        .library
        .db()
        .get_playlist_tracks(playlist_id)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn add_tracks_to_playlist(
    state: State<'_, Arc<DesktopState>>,
    playlist_id: i64,
    track_ids: Vec<i64>,
) -> CmdResult<()> {
    state
        .library
        .db()
        .add_tracks_to_playlist(playlist_id, &track_ids)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn remove_playlist_item(
    state: State<'_, Arc<DesktopState>>,
    playlist_id: i64,
    position: i64,
) -> CmdResult<()> {
    state
        .library
        .db()
        .remove_playlist_item(playlist_id, position)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn reorder_playlist(
    state: State<'_, Arc<DesktopState>>,
    playlist_id: i64,
    ordered_track_ids: Vec<i64>,
) -> CmdResult<()> {
    state
        .library
        .db()
        .reorder_playlist(playlist_id, &ordered_track_ids)
        .map_err(|e| e.to_ui_error())
}

#[tauri::command]
pub fn enter_pure_audio_tray(app: AppHandle, state: State<'_, Arc<DesktopState>>) {
    if let Ok(mut guard) = state.telemetry_channel.lock() {
        *guard = None;
    }
    hide_or_destroy_main_window(&app, true, &state.window_visible);
}

#[tauri::command]
pub fn set_window_visibility(state: State<'_, Arc<DesktopState>>, visible: bool) {
    state.window_visible.store(visible, Ordering::SeqCst);
}

/// Expand dropped/picked files, `.cue` sheets, and directories into playable [`QueueItemView`]s
/// without forcing permanent library import.
pub fn build_queue_items_from_paths(
    state: &DesktopState,
    paths: &[PathBuf],
) -> CmdResult<Vec<QueueItemView>> {
    let mut flat_cues = Vec::new();
    let mut flat_audio = Vec::new();
    let mut stack = paths.to_vec();

    while let Some(p) = stack.pop() {
        if p.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&p) {
                let mut children: Vec<_> = entries.flatten().map(|e| e.path()).collect();
                children.sort();
                children.reverse();
                stack.extend(children);
            }
        } else if p.is_file() {
            if is_cue_extension(&p) {
                flat_cues.push(p);
            } else if is_supported_audio_extension(&p) {
                flat_audio.push(p);
            }
        }
    }

    let mut out = Vec::new();
    let mut cue_covered = std::collections::HashSet::new();

    for cue_path in flat_cues {
        let sheet = parse_cue_file(&cue_path).map_err(|e| e.to_ui_error())?;
        for block in sheet.files {
            if !block.resolved_audio_path.is_file() {
                continue;
            }
            let target_str = normalize_path_str(&block.resolved_audio_path);
            cue_covered.insert(target_str.clone());
            let meta = probe_audio_file(&block.resolved_audio_path).map_err(|e| e.to_ui_error())?;
            let cover_hash = try_ingest_cover_optional(state, &block.resolved_audio_path, &meta);
            let total_frames = (u128::from(meta.duration_ms) * u128::from(meta.sample_rate)) / 1000;
            let total_frames_u64 = u64::try_from(total_frames).unwrap_or(0);

            for (idx, tr) in block.tracks.iter().enumerate() {
                let start_frame = cd_frames_to_pcm_frames(tr.index01_cd_frames, meta.sample_rate);
                let end_frame = block.tracks.get(idx + 1).map(|nt| {
                    cd_frames_to_pcm_frames(nt.index01_cd_frames, meta.sample_rate).max(start_frame)
                });
                let slice_frames = match end_frame {
                    Some(ef) => ef.saturating_sub(start_frame),
                    None => total_frames_u64.saturating_sub(start_frame),
                };
                let duration_ms = if meta.sample_rate > 0 {
                    u64::try_from((u128::from(slice_frames) * 1000) / u128::from(meta.sample_rate))
                        .unwrap_or(0)
                } else {
                    0
                };
                out.push(QueueItemView {
                    uid: state.alloc_queue_uid(),
                    db_track_id: None,
                    title: tr
                        .title
                        .clone()
                        .unwrap_or_else(|| format!("Track {:02}", tr.track_number)),
                    artist: tr
                        .performer
                        .clone()
                        .or_else(|| sheet.album_performer.clone())
                        .or_else(|| meta.artist.clone()),
                    album: sheet.album_title.clone().or_else(|| meta.album.clone()),
                    file_path: target_str.clone(),
                    duration_ms,
                    sample_rate: meta.sample_rate,
                    bit_depth: meta.bit_depth,
                    channels: meta.channels,
                    codec: meta.codec.clone(),
                    cover_hash: cover_hash.clone(),
                    start_frame,
                    end_frame,
                    sample_format: Some(meta.sample_format),
                });
            }
        }
    }

    for audio_path in flat_audio {
        let norm_str = normalize_path_str(&audio_path);
        if cue_covered.contains(&norm_str) {
            continue;
        }
        let meta = probe_audio_file(&audio_path).map_err(|e| e.to_ui_error())?;
        let cover_hash = try_ingest_cover_optional(state, &audio_path, &meta);
        out.push(QueueItemView {
            uid: state.alloc_queue_uid(),
            db_track_id: None,
            title: meta.title,
            artist: meta.artist,
            album: meta.album,
            file_path: norm_str,
            duration_ms: meta.duration_ms,
            sample_rate: meta.sample_rate,
            bit_depth: meta.bit_depth,
            channels: meta.channels,
            codec: meta.codec,
            cover_hash,
            start_frame: 0,
            end_frame: None,
            sample_format: Some(meta.sample_format),
        });
    }

    Ok(out)
}

fn try_ingest_cover_optional(
    state: &DesktopState,
    audio_path: &Path,
    meta: &bp_library::tags::ProbedTrackMetadata,
) -> Option<String> {
    if let Some(cov) = meta.cover.as_ref()
        && let Ok(Some(rec)) = state
            .library
            .art_cache()
            .ingest_cover_bytes(state.library.db(), &cov.data)
    {
        return Some(rec.hash);
    }
    if let Some(folder_art) = ArtCache::find_folder_cover(audio_path)
        && let Ok(bytes) = std::fs::read(&folder_art)
        && let Ok(Some(rec)) = state
            .library
            .art_cache()
            .ingest_cover_bytes(state.library.db(), &bytes)
    {
        return Some(rec.hash);
    }
    None
}
