// `set_session_name` — set or clear a user name override for one session.
//
// Like mute, the session map is actor-owned (the watcher actor is the single
// writer), so this command mutates nothing directly: it sends a `SetName`
// message into the actor, which stores the override and re-emits
// `sessions-update`. An empty name clears the override, reverting the displayed
// name to the conversation's auto title (or the folder). The override is in-
// memory and lasts the session's lifetime, not across restarts.
//
// A session running inside a dock terminal shares a name with that terminal —
// the frontend mirrors this rename to `term_rename` so the two stay identical,
// which also lets the name survive a reopen+resume of an ended dock session.

use crate::watcher::{WatcherMsg, WatcherTx};
use tauri::State;

/// Set (`name` non-empty) or clear (empty/whitespace) the user name override for
/// `session_id`. Errors only if the watcher actor has shut down (app exiting),
/// where there's nothing left to rename.
#[tauri::command]
pub fn set_session_name(
    session_id: String,
    name: String,
    tx: State<'_, WatcherTx>,
) -> Result<(), String> {
    let trimmed = name.trim();
    let custom_name = (!trimmed.is_empty()).then(|| trimmed.to_string());
    tx.send(WatcherMsg::SetName { session_id, custom_name })
        .map_err(|e| format!("watcher unavailable: {e}"))
}
