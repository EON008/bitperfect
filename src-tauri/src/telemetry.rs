//! Visibility-gated telemetry publisher (~20 Hz) + continuous SMTC & PowerLock synchronization.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use bp_engine::PlaybackState;
use tauri::{AppHandle, Emitter, Manager};

use crate::state::DesktopState;
use crate::win32::SmtcMeta;

const VISIBLE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const HIDDEN_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Spawn the background telemetry/OS-sync loop cleanly bound to `quit_requested`.
pub fn spawn_telemetry_loop(app: AppHandle) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("bp-telemetry".to_owned())
        .spawn(move || {
            let mut last_state: Option<PlaybackState> = None;
            let mut last_track_uid: Option<u64> = None;

            loop {
                let state = app.state::<Arc<DesktopState>>();
                if state.quit_requested.load(Ordering::Acquire) {
                    break;
                }

                let snap = state.engine_handle.snapshot();

                if last_state != Some(snap.state) {
                    last_state = Some(snap.state);
                    state
                        .power_lock
                        .set_playing(snap.state == PlaybackState::Playing);
                    state.smtc.update_playback_state(snap.state);
                }

                if snap.active_track_id != last_track_uid {
                    last_track_uid = snap.active_track_id;
                    if let Some(uid) = snap.active_track_id {
                        if let Some(item) = state.find_queue_item_by_uid(uid) {
                            state.smtc.update_metadata(SmtcMeta {
                                title: item.title,
                                artist: item.artist.unwrap_or_default(),
                                album: item.album.unwrap_or_default(),
                            });
                        }
                    } else {
                        state.smtc.update_metadata(SmtcMeta {
                            title: "bitperfect".to_owned(),
                            artist: String::new(),
                            album: String::new(),
                        });
                    }
                }

                let is_visible = state.window_visible.load(Ordering::Acquire);
                if is_visible {
                    if let Ok(guard) = state.telemetry_channel.lock()
                        && let Some(channel) = guard.as_ref()
                    {
                        let _ = channel.send(snap);
                    }
                    if state.devices_dirty.swap(false, Ordering::AcqRel) {
                        let _ = app.emit("bp://devices-changed", ());
                    }
                    thread::sleep(VISIBLE_POLL_INTERVAL);
                } else {
                    thread::sleep(HIDDEN_POLL_INTERVAL);
                }
            }
        })
        .ok()
}
