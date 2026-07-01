// The usage-refresh command: force a fresh account-usage (5h / weekly) reading
// by driving the hidden refresh session (see `crate::refresh`). Fast — it only
// kicks off a turn; the new numbers arrive over the usual `usage-update` event a
// few seconds later. Cold-starts the session on the first call, reuses it after.

use crate::refresh::RefreshManager;
use tauri::{AppHandle, State};

#[tauri::command]
pub fn refresh_usage(app: AppHandle, mgr: State<'_, RefreshManager>) -> Result<(), String> {
    mgr.refresh(&app)
}
