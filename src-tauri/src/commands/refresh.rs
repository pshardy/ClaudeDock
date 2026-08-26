// The usage-refresh command: force a fresh account-usage (5h / weekly) reading
// by driving the hidden refresh session (see `crate::refresh`). Returns as soon
// as the `/usage` cycle worker is started; the new numbers arrive over the usual
// `usage-update` event a few seconds later. Cold-starts the session on the first
// call, reuses it after. It spends no account quota — no turn is ever requested.

use crate::refresh::RefreshManager;
use tauri::{AppHandle, State};

#[tauri::command]
pub fn refresh_usage(app: AppHandle, mgr: State<'_, RefreshManager>) -> Result<(), String> {
    mgr.refresh(&app)
}
