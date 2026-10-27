// Decide whether a "waiting" transition should raise a native toast, and raise
// it. Before the per-session gates, two global ones: notifications disabled in
// Settings, and this PC hosting a Steam Remote Play stream (a toast would show
// up on the streaming client's screen). Then three suppression gates, all logged:
//   0. muted      — the user muted notifications for this session.
//   1. foreground — the hosting IDE window is already the active window, or
//                   (dock-hosted) its terminal is selected in the foregrounded
//                   viewport. Either way the user is already looking at it.
//   2. episode    — we already toasted this session's current waiting episode
//                   (one toast per turn; resets only when it next goes Busy).

use crate::logging;
use crate::watcher::{short_cwd, SessionSnapshot};
use crate::win;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Manager, Runtime};

/// Sessions we've already toasted for in their *current* waiting episode. An
/// entry means "toasted, still waiting"; it's removed when the session next goes
/// Busy (`on_active`) — a new turn / the user responded — or when it ends
/// (`on_gone`). This is what makes a toast fire once per turn rather than once
/// per Waiting edge: the display can re-enter Waiting within one episode (you
/// glance at it, clearing the done-latch to Idle, then Claude's ~60s idle-prompt
/// `Notification` hook re-raises Waiting) without toasting again.
fn notified() -> &'static Mutex<HashSet<String>> {
    static NOTIFIED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    NOTIFIED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// A session resumed work (entered Busy) — the user responded or a new turn
/// began. End its waiting episode so the next turn-end toasts again.
pub fn on_active(session_id: &str) {
    let mut set = notified().lock().unwrap_or_else(|p| p.into_inner());
    if set.remove(session_id) {
        logging::log(&format!("notify episode reset session={session_id} (busy)"));
    }
}

/// A session ended — forget any episode state so a returning id (e.g. /resume)
/// starts clean.
pub fn on_gone(session_id: &str) {
    notified()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(session_id);
}

/// A session just entered the Waiting state. Fire a toast unless suppressed.
pub fn on_waiting<R: Runtime>(app: &AppHandle<R>, snap: &SessionSnapshot) {
    let sid = &snap.session_id;

    let cfg = crate::settings::read(app);
    // Gate -1: notifications turned off globally in Settings → never toast.
    if !cfg.notifications_enabled {
        logging::log(&format!(
            "SUPPRESS notify session={sid} reason=notifications-disabled"
        ));
        return;
    }
    // Gate -1a: a Steam Remote Play stream is active → the toast would appear on
    // the TV or phone the user is streaming to. Checked per toast rather than
    // polled, so toasts resume as soon as the stream ends. Runs before the
    // episode gate, so a suppressed toast does not count as this turn's toast.
    if cfg.silence_while_streaming && win::is_steam_streaming() {
        logging::log(&format!("SUPPRESS notify session={sid} reason=steam-streaming"));
        return;
    }
    // Gate -1b: the session is hidden from the panel (SDK/agent sessions, when
    // that setting is on) → don't raise attention for a row the user can't see.
    if cfg.hide_sdk_sessions && snap.host == "SDK" {
        logging::log(&format!("SUPPRESS notify session={sid} reason=hidden-sdk"));
        return;
    }

    // Gate 0: the user muted this session → never toast it.
    if snap.muted {
        logging::log(&format!("SUPPRESS notify session={sid} reason=muted"));
        return;
    }

    // Gate 1: the hosting IDE is already foreground → the user sees it; no toast.
    if let Some(ide) = &snap.ide {
        if win::is_foreground(ide.hwnd) {
            logging::log(&format!(
                "SUPPRESS notify session={sid} reason=ide-foreground ({})",
                ide.host
            ));
            return;
        }
    }

    // Gate 1b: dock-hosted and its terminal is on screen in the foregrounded
    // viewport → the user is watching it happen; no toast.
    if let Some(tid) = &snap.dock_terminal_id {
        if let Some(mgr) = app.try_state::<crate::term::TermManager>() {
            if mgr.is_attended(app, tid) {
                logging::log(&format!(
                    "SUPPRESS notify session={sid} reason=terminal-foreground ({tid})"
                ));
                return;
            }
        }
    }

    // Gate 2: one toast per waiting episode. The entry persists from this toast
    // until the session next goes Busy (`on_active`), so a display that re-enters
    // Waiting within the same turn — you glanced at it (clearing the done-latch
    // to Idle) and Claude's ~60s idle-prompt `Notification` hook then re-raised
    // Waiting — does not toast a second time.
    {
        let mut set = notified().lock().unwrap_or_else(|p| p.into_inner());
        if !set.insert(sid.clone()) {
            logging::log(&format!(
                "SUPPRESS notify session={sid} reason=already-toasted-this-episode"
            ));
            return;
        }
    }

    // Fire. Prefer the resolved IDE label; fall back to the entrypoint host.
    let host = snap
        .ide
        .as_ref()
        .map(|w| w.host.clone())
        .unwrap_or_else(|| snap.host.clone());
    // Same precedence the panel shows: a manual rename, then the conversation's
    // auto title, then the session-file name — so the toast names the session the
    // way the user sees it, falling back to the folder.
    let location = [
        snap.custom_name.as_deref(),
        snap.ai_title.as_deref(),
        snap.name.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|n| !n.is_empty())
    .map(str::to_string)
    .unwrap_or_else(|| short_cwd(&snap.cwd));
    let title = format!("Claude needs input — {location}");
    // Say WHAT it needs, not just that it's waiting: the hook's message (or the
    // last reply for the "finished, awaiting you" latch), plus the task line so
    // same-folder sessions are tellable apart from the toast alone.
    let what = match (&snap.waiting_message, &snap.last_reply) {
        (Some(m), _) => m.clone(),
        (None, Some(r)) => format!("Done — {r}"),
        (None, None) => format!("{location} is waiting for your response."),
    };
    let body = match &snap.current_task {
        Some(task) => format!("{what}\n{host} · {task}"),
        None => format!("{what}\n{host}"),
    };

    match super::toast(app, sid, &title, &body) {
        Ok(()) => logging::log(&format!("NOTIFY session={sid} host={host} ({location})")),
        Err(e) => logging::log(&format!("NOTIFY failed session={sid}: {e}")),
    }
}
