// `focus_window` — bring a session's hosting IDE window to the foreground.
//
// The command takes only `session_id`. It resolves the *current* window from the
// shared session registry (the actor's read-only mirror) rather than trusting a
// handle from the frontend — so a window that closed and had its HWND recycled
// to another process can't trick us into focusing a stranger's window. The
// recycling/identity and foreground-lock handling all live in `win::focus`; here
// we only resolve the session, delegate, log, and translate the outcome into a
// user-facing message the panel surfaces on failure.

use crate::logging;
use crate::state::SessionRegistry;
use crate::win::{self, FocusOutcome};
use tauri::State;

/// Resolve the current IDE window for `session_id` from the shared registry and
/// bring it to the foreground. Returns the raw `FocusOutcome` (callers map it).
///
/// Resolving server-side from the registry — rather than trusting a handle from
/// the caller — means a window that closed and had its HWND recycled to another
/// process can't trick us into focusing a stranger's window. Shared by the
/// `focus_window` command (panel click) and the toast-click handler (lib.rs).
pub fn focus_session(session_id: &str, registry: &SessionRegistry) -> FocusOutcome {
    let ide = {
        let guard = registry.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .iter()
            .find(|s| s.session_id == session_id)
            .and_then(|s| s.ide.clone())
    };
    let Some(ide) = ide else {
        return FocusOutcome::NoWindow;
    };

    let outcome = win::focus_ide_window(ide.hwnd, ide.pid);
    logging::log(&format!(
        "FOCUS session={session_id} hwnd=0x{:X} pid={} -> {}",
        ide.hwnd,
        ide.pid,
        outcome.label()
    ));
    outcome
}

/// Focus the IDE window hosting `session_id`. Returns a user-facing error string
/// when the session has no window, the window is gone, the handle no longer
/// belongs to the session, or the OS refuses the foreground change.
#[tauri::command]
pub fn focus_window(session_id: String, registry: State<'_, SessionRegistry>) -> Result<(), String> {
    match focus_session(&session_id, registry.inner()) {
        FocusOutcome::Ok => Ok(()),
        FocusOutcome::NoWindow => Err("This session has no focusable window.".into()),
        FocusOutcome::Gone => Err("That window no longer exists.".into()),
        FocusOutcome::Recycled => Err("That window no longer belongs to the session.".into()),
        FocusOutcome::DeniedElevated => Err(
            "Can't focus this window — the IDE is running as administrator. \
             Restart ClaudeDock as administrator to focus it."
                .into(),
        ),
        FocusOutcome::Denied => Err("Windows wouldn't bring that window forward.".into()),
        FocusOutcome::Unsupported => Err("Window focus is only supported on Windows.".into()),
    }
}
