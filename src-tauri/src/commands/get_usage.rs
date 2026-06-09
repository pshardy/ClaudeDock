// `get_usage` — return the last account-usage report on demand.
//
// The actor emits `usage-update` whenever the readings change (plus a slow
// heartbeat), but a panel that mounts between reports would show nothing until
// the next one. This seeds it from the same mirror the events are built from —
// including the startup snapshot seed, so last-known usage survives restarts.
// `None` until any session has reported (e.g. API-key setups never do).

use crate::state::UsageRegistry;
use crate::watcher::UsageState;
use tauri::State;

/// The latest usage report — the same shape as the `usage-update` event payload.
#[tauri::command]
pub fn get_usage(registry: State<'_, UsageRegistry>) -> Option<UsageState> {
    registry.lock().unwrap_or_else(|p| p.into_inner()).clone()
}
