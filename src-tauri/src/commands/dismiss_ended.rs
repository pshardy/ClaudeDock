// `dismiss_ended` — drop "recently ended" tombstones from the panel.
//
// The recently-ended list is actor-owned (the watcher actor is the single
// writer of the session map), so this command mutates nothing directly: it
// sends a `DismissEnded` message into the actor, which removes the entry (or
// clears the whole list) and re-emits `sessions-update`. `session_id` is
// `Some(id)` to drop one, omitted/`None` to clear all.

use crate::watcher::{WatcherMsg, WatcherTx};
use tauri::State;

/// Remove one recently-ended tombstone (`session_id` given) or all of them
/// (`session_id` omitted). Errors only if the watcher actor has shut down (app
/// exiting), where there's nothing left to dismiss.
#[tauri::command]
pub fn dismiss_ended(
    session_id: Option<String>,
    tx: State<'_, WatcherTx>,
) -> Result<(), String> {
    tx.send(WatcherMsg::DismissEnded { session_id })
        .map_err(|e| format!("watcher unavailable: {e}"))
}
