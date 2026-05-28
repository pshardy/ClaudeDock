// `get_sessions` — return the current session list on demand.
//
// The watcher emits `sessions-update` on every change, but a panel that opens
// between emits would sit blank for up to one poll cycle (~2.5s). This command
// lets the frontend seed itself immediately on mount from the same shared
// registry the events are built from, so first paint is instant.

use crate::state::SessionRegistry;
use crate::watcher::SessionSnapshot;
use tauri::State;

/// A snapshot of the current sessions — the same shape as the `sessions-update`
/// event payload.
#[tauri::command]
pub fn get_sessions(registry: State<'_, SessionRegistry>) -> Vec<SessionSnapshot> {
    registry.lock().unwrap_or_else(|p| p.into_inner()).clone()
}
