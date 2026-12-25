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
use crate::nav::{self, NavEntry};
use crate::state::SessionRegistry;
use crate::win::{self, FocusOutcome};
use tauri::{AppHandle, Manager, Runtime, State};

/// Bring `session_id`'s host to the user: dock-hosted sessions select their
/// embedded terminal (showing the viewport beside the panel); IDE-hosted ones
/// get their window foregrounded. Returns the raw `FocusOutcome` (callers map
/// it).
///
/// Resolving server-side from the registry — rather than trusting a handle from
/// the caller — means a window that closed and had its HWND recycled to another
/// process can't trick us into focusing a stranger's window. Shared by the
/// `focus_window` command (panel click) and the toast-click handler (lib.rs).
pub fn focus_session<R: Runtime>(
    app: &AppHandle<R>,
    session_id: &str,
    registry: &SessionRegistry,
) -> FocusOutcome {
    let (ide, dock_terminal_id, ended) = {
        let guard = registry.lock().unwrap_or_else(|p| p.into_inner());
        match guard.iter().find(|s| s.session_id == session_id) {
            Some(s) => (s.ide.clone(), s.dock_terminal_id.clone(), s.ended_at.is_some()),
            None => (None, None, false),
        }
    };

    // Dock-hosted: "focus" = show our own viewport on that terminal. Checked
    // first — these sessions have no IDE window by construction.
    if let Some(tid) = dock_terminal_id {
        let outcome = match app.try_state::<crate::term::TermManager>() {
            Some(mgr) => match mgr.select(app, Some(tid.clone())) {
                Ok(()) => FocusOutcome::Ok,
                Err(_) => FocusOutcome::TerminalGone,
            },
            None => FocusOutcome::TerminalGone,
        };
        logging::log(&format!(
            "FOCUS session={session_id} terminal={tid} -> {}",
            outcome.label()
        ));
        return outcome;
    }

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
    // The back/forward history drops a window once no live session runs in it,
    // so an ended session's window is not recorded.
    if matches!(outcome, FocusOutcome::Ok) && !ended {
        nav::visit(app, NavEntry::Window { hwnd: ide.hwnd, pid: ide.pid });
    }
    outcome
}

/// Focus the IDE window hosting `session_id`. Returns a user-facing error string
/// when the session has no window, the window is gone, the handle no longer
/// belongs to the session, or the OS refuses the foreground change.
#[tauri::command]
pub fn focus_window(
    app: AppHandle,
    session_id: String,
    registry: State<'_, SessionRegistry>,
) -> Result<(), String> {
    outcome_result(focus_session(&app, &session_id, registry.inner()))
}

/// Turns a focus outcome into a command result, whose error is the message the
/// panel shows.
pub fn outcome_result(outcome: FocusOutcome) -> Result<(), String> {
    match outcome {
        FocusOutcome::Ok => Ok(()),
        FocusOutcome::NoWindow => Err("This session has no focusable window.".into()),
        FocusOutcome::Gone => Err("That window no longer exists.".into()),
        FocusOutcome::TerminalGone => Err("That terminal is no longer open.".into()),
        FocusOutcome::Recycled => Err("That window no longer belongs to the session.".into()),
        FocusOutcome::DeniedElevated => Err(
            "Can't focus this window — the IDE is running as administrator. \
             Restart Claude Dock as administrator to focus it."
                .into(),
        ),
        FocusOutcome::Denied => Err("Windows wouldn't bring that window forward.".into()),
        FocusOutcome::Unsupported => Err("Window focus is only supported on Windows.".into()),
    }
}
