// Phase 2: notification dispatch.
//
// One entry point (`dispatcher::on_waiting`) bridges a session's transition into
// the Waiting or Unseen state to a native Windows toast, behind two gates: suppress when
// the hosting IDE is already the foreground window (the user is already looking
// at it), and debounce repeat toasts for the same session. Every fire and every
// suppression is logged with a reason, so the Phase 2 gate is auditable.

pub mod dispatcher;

#[cfg(windows)]
mod win_identity;
#[cfg(windows)]
mod win_toast;

/// Our toast AppUserModelID. Matches the bundle identifier so dev builds (where
/// we register it ourselves) and installed builds (where the notification plugin
/// would stamp this same id) attribute toasts identically. A debug build uses its
/// own identifier, so registering it does not rewrite the release build's
/// registry entry, whose IconUri points into the app data directory.
#[cfg(all(windows, not(debug_assertions)))]
const APP_USER_MODEL_ID: &str = "com.claudedock.dev";
#[cfg(all(windows, debug_assertions))]
const APP_USER_MODEL_ID: &str = crate::devbuild::IDENTIFIER;

/// Register the toast identity (AUMID + "ClaudeDock" display name + icon) so
/// Windows stops attributing our toasts to PowerShell. Call once at startup;
/// a no-op off Windows.
#[cfg(windows)]
pub fn init_identity<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    win_identity::register(app, APP_USER_MODEL_ID);
}

#[cfg(not(windows))]
pub fn init_identity<R: tauri::Runtime>(_app: &tauri::AppHandle<R>) {}

/// Raise a native toast for `session_id`. On Windows we own the AUMID (so it
/// reads "ClaudeDock") and tag a protocol-activation launch arg so a click
/// focuses the session; elsewhere we defer to the cross-platform plugin.
pub fn toast<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    session_id: &str,
    title: &str,
    body: &str,
) -> Result<(), String> {
    toast_link(app, &format!("claudedock://focus/{session_id}"), title, body)
}

/// Raise a native toast whose click opens `link`, a `claudedock://` URI that
/// this dock handles. Off Windows a click does nothing.
pub fn toast_link<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    link: &str,
    title: &str,
    body: &str,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let _ = app; // toast identity is process-wide; no handle needed here
        win_toast::show(APP_USER_MODEL_ID, link, title, body)
    }
    #[cfg(not(windows))]
    {
        let _ = link; // click handling is Windows-only for now
        use tauri_plugin_notification::NotificationExt;
        app.notification()
            .builder()
            .title(title)
            .body(body)
            .show()
            .map_err(|e| e.to_string())
    }
}
