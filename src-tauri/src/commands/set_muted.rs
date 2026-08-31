// `set_session_muted` — toggle notification muting for one session.
//
// Mute is actor-owned state (the watcher actor is the single writer of the
// session map), so this command mutates nothing directly: it sends a `SetMuted`
// message into the actor, which flips the flag and re-emits `sessions-update` so
// the panel updates. The notification dispatcher reads the flag to suppress
// toasts. Mute is in-memory and lasts the session's lifetime, not across restarts.

use crate::watcher::{WatcherMsg, WatcherTx};
use tauri::State;

/// Mute (or unmute) notifications for `session_id`. Returns an error only if the
/// watcher actor has shut down (app exiting), in which case there's nothing to
/// notify anyway.
#[tauri::command]
pub fn set_session_muted(
    session_id: String,
    muted: bool,
    tx: State<'_, WatcherTx>,
) -> Result<(), String> {
    tx.send(WatcherMsg::SetMuted {
        session_ids: vec![session_id],
        muted,
    })
    .map_err(|e| format!("watcher unavailable: {e}"))
}
