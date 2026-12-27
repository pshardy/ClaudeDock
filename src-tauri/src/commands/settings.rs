// Settings RPC: read the current app settings and apply a new set. The frontend
// holds the whole `Settings` object and sends it back wholesale; `update` diffs
// it against the store to run only the side effects that changed (see
// `settings::update`), so a no-op save never re-toggles the OS autostart.

use crate::settings::{self, Settings, SettingsPatch};
use tauri::{AppHandle, Manager};
use tauri_plugin_autostart::ManagerExt;

/// Toggle the standalone Settings window — the panel's gear button. Hides it if
/// it's already open, otherwise shows and focuses it (it's a static, hidden-at-
/// startup window). Closing it just hides, matching the tray-lives-on pattern.
#[tauri::command]
pub fn toggle_settings(app: AppHandle) {
    if let Some(window) = app.get_webview_window("settings") {
        if window.is_visible().unwrap_or(false) {
            let _ = window.hide();
        } else {
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
}

/// Current settings, with `autostart` reflecting the live OS state (it can be
/// changed outside the app, so don't trust the persisted copy on read).
#[tauri::command]
pub fn get_settings(app: AppHandle) -> Settings {
    let mut s = settings::read(&app);
    s.autostart = app.autolaunch().is_enabled().unwrap_or(s.autostart);
    s
}

/// Apply a partial settings change (only the fields the user touched); returns
/// the reconciled result (autostart may differ from the request if the registry
/// write failed). Broadcasts `settings-update` to every window.
#[tauri::command]
pub fn set_settings(app: AppHandle, patch: SettingsPatch) -> Settings {
    settings::update(&app, patch)
}

/// Save the panel's and the open terminal viewport's current position and
/// size as the default. With `apply_to_all`, every open terminal also takes
/// it as its remembered position and is linked to the dock again. Fails when
/// no terminal viewport is open. Synchronous, so it runs on the main thread
/// like the window moves it measures.
#[tauri::command]
pub fn save_default_layout(app: AppHandle, apply_to_all: bool) -> Result<Settings, String> {
    crate::layout::save_default(&app, apply_to_all)
}

/// Move the panel and the viewport to the saved default, and make it every
/// terminal's remembered position. Synchronous for the same reason as
/// `save_default_layout`.
#[tauri::command]
pub fn reset_layout(app: AppHandle) -> Result<(), String> {
    crate::layout::reset(&app)
}

/// Whether nobody can be looking at the panel (see `win::unseen`). The event
/// `panel-unseen` tells of each change.
#[tauri::command]
pub fn panel_unseen() -> bool {
    crate::win::unseen::is_unseen()
}
