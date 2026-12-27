// Decide whether a session entering `Waiting` (it needs you) or `Unseen` (its
// turn finished while you were away) should raise a native toast, and raise it.
// While a dock on another PC is connected, that dock notifies instead, so an
// event is told once (`remote::server::hand_over`). Its own settings then
// decide, so the global gates here are skipped, and `on_remote` is what runs
// over there.
// Before the per-session gates come the global ones: notifications disabled in
// Settings, a finished turn when Settings asks for "needs you" toasts only, and
// this PC hosting a Steam Remote Play stream (a toast would show up on the
// streaming client's screen). Then three suppression gates, all logged:
//   0. muted      — the user muted notifications for this session.
//   1. foreground — the hosting IDE window is already the active window, or
//                   (dock-hosted) its terminal is selected in the foregrounded
//                   viewport. Either way the user is already looking at it.
//   2. episode    — we already toasted this session's current episode (one
//                   toast per turn; resets only when it next goes Busy). A
//                   "needs you" toast may still follow a "finished" one.

use crate::logging;
use crate::watcher::{short_cwd, Activity, SessionSnapshot};
use crate::win;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Manager, Runtime};

/// Sessions we've already toasted for in their *current* episode, mapped to
/// whether that episode has had a "needs you" toast (`true`) or only a
/// "finished" one (`false`). An entry is removed when the session next goes
/// Busy (`on_active`) — a new turn / the user responded — or when it ends
/// (`on_gone`). This is what makes a toast fire once per turn rather than once
/// per edge: the display can re-enter `Waiting` within one episode without
/// toasting again. See `claim_episode` for the one exception.
fn notified() -> &'static Mutex<HashMap<String, bool>> {
    static NOTIFIED: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    NOTIFIED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether a toast may fire for `sid` in its current episode, recording it if
/// so. `needs_you` is true for a `Waiting` toast and false for an `Unseen`
/// ("finished") one. The first toast of an episode always fires. After that,
/// only a "needs you" toast that follows a "finished" one fires. That case is a
/// session that finished while you were away, which you glanced at (so it went
/// `Unseen` to `Idle`), and which then asked a question or a permission before
/// the next prompt. The "finished" toast didn't say it needs you, so this one
/// must.
fn claim_episode(map: &mut HashMap<String, bool>, sid: &str, needs_you: bool) -> bool {
    match map.get_mut(sid) {
        None => {
            map.insert(sid.to_string(), needs_you);
            true
        }
        Some(had_needs_you) if needs_you && !*had_needs_you => {
            *had_needs_you = true;
            true
        }
        Some(_) => false,
    }
}

/// A session resumed work (entered Busy) — the user responded or a new turn
/// began. End its waiting episode so the next turn-end toasts again.
pub fn on_active(session_id: &str) {
    let mut map = notified().lock().unwrap_or_else(|p| p.into_inner());
    if map.remove(session_id).is_some() {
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

/// A session just entered `Waiting` (it needs you) or `Unseen` (its turn
/// finished while you weren't looking), and `snap.activity` holds the new
/// state. Fire a toast unless suppressed.
pub fn on_waiting<R: Runtime>(app: &AppHandle<R>, snap: &SessionSnapshot) {
    let sid = &snap.session_id;

    let needs_you = snap.activity != Activity::Unseen;
    let handed_over = crate::remote::server::is_watched(app);
    // The global gates run before the episode gate, so a suppressed toast does
    // not count as this turn's toast, and a question asked later in the same
    // episode still toasts.
    if !handed_over {
        if let Some(reason) = globally_silent(app, needs_you, &snap.host) {
            logging::log(&format!("SUPPRESS notify session={sid} reason={reason}"));
            return;
        }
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

    // Gate 2: one toast per episode, except that a "needs you" toast may follow
    // a "finished" one. The entry persists from this toast until the session
    // next goes Busy (`on_active`). See `claim_episode`.
    {
        let mut map = notified().lock().unwrap_or_else(|p| p.into_inner());
        if !claim_episode(&mut map, sid, needs_you) {
            logging::log(&format!(
                "SUPPRESS notify session={sid} reason=already-toasted-this-episode"
            ));
            return;
        }
    }

    if handed_over && crate::remote::server::hand_over(app, sid, needs_you) {
        logging::log(&format!("NOTIFY session={sid} handed to a dock on another PC"));
        return;
    }
    raise(app, snap, needs_you);
}

/// A dock on another PC was to tell the user about this session, and went away
/// before it confirmed that. Nothing is told if the session moved on since then.
pub fn on_missed<R: Runtime>(app: &AppHandle<R>, session_id: &str, needs_you: bool) {
    let snap = app.try_state::<crate::state::SessionRegistry>().and_then(|reg| {
        crate::state::read_registry(&reg).iter().find(|s| s.session_id == session_id).cloned()
    });
    let Some(snap) = snap.filter(|s| s.ended_at.is_none() && !s.muted) else {
        return;
    };
    let still = if needs_you { Activity::Waiting } else { Activity::Unseen };
    if snap.activity != still || crate::remote::server::hand_over(app, session_id, needs_you) {
        return;
    }
    match globally_silent(app, needs_you, &snap.host) {
        Some(reason) => logging::log(&format!("SUPPRESS notify session={session_id} reason={reason}")),
        None => raise(app, &snap, needs_you),
    }
}

/// Raises the toast for one of this PC's own sessions.
fn raise<R: Runtime>(app: &AppHandle<R>, snap: &SessionSnapshot, needs_you: bool) {
    let sid = &snap.session_id;
    // Prefer the resolved IDE label; fall back to the entrypoint host.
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
    let title = if needs_you {
        format!("Claude needs input — {location}")
    } else {
        format!("Claude finished — {location}")
    };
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

/// Why this dock raises no toast at all right now for a session of `host`, or
/// `None` when it may.
fn globally_silent<R: Runtime>(app: &AppHandle<R>, needs_you: bool, host: &str) -> Option<&'static str> {
    let cfg = crate::settings::read(app);
    if !cfg.notifications_enabled {
        return Some("notifications-disabled");
    }
    // Settings asks for toasts only when a session needs you, and this is a
    // finished turn.
    if !needs_you && cfg.notify_on == crate::settings::NOTIFY_ON_NEEDS_YOU {
        return Some("finished-turns-off");
    }
    // The toast would appear on the TV or phone the user is streaming to.
    // Checked per toast rather than polled, so toasts resume as soon as the
    // stream ends.
    if cfg.silence_while_streaming && win::is_steam_streaming() {
        return Some("steam-streaming");
    }
    // The panel doesn't show the session, so there is no row to go to.
    if cfg.hide_sdk_sessions && host == "SDK" {
        return Some("hidden-sdk");
    }
    None
}

/// A session on another PC needs the user or finished. That PC's dock has
/// already left out muted sessions and repeats.
///
/// The toast names the PC and the state only. Windows keeps toasts in its
/// notification center, and nothing of a conversation on another PC is saved
/// here.
pub fn on_remote<R: Runtime>(app: &AppHandle<R>, session: &crate::remote::client::SessionRef, needs_you: bool) {
    let key = &session.key;
    if let Some(reason) = globally_silent(app, needs_you, &session.host) {
        logging::log(&format!("SUPPRESS notify session={key} reason={reason}"));
        return;
    }
    let attended = match (&session.terminal, app.try_state::<crate::term::TermManager>()) {
        (Some(view), Some(mgr)) => mgr.is_attended(app, view),
        _ => false,
    };
    if attended {
        logging::log(&format!("SUPPRESS notify session={key} reason=terminal-foreground"));
        return;
    }
    let pc = &session.pc_name;
    let (title, body) = if needs_you {
        (format!("Claude needs input on {pc}"), "Click to open the session.")
    } else {
        (format!("Claude finished on {pc}"), "Click to open the session.")
    };
    match super::toast_link(app, &format!("claudedock://remote/{key}"), &title, body) {
        Ok(()) => logging::log(&format!("NOTIFY session={key}")),
        Err(e) => logging::log(&format!("NOTIFY failed session={key}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::claim_episode;
    use std::collections::HashMap;

    #[test]
    fn one_toast_per_episode_except_needs_you_after_finished() {
        let mut map = HashMap::new();
        // A finished turn toasts once; a repeat finish in the episode doesn't.
        assert!(claim_episode(&mut map, "a", false));
        assert!(!claim_episode(&mut map, "a", false));
        // A question after that "finished" toast still toasts, once.
        assert!(claim_episode(&mut map, "a", true));
        assert!(!claim_episode(&mut map, "a", true));
        assert!(!claim_episode(&mut map, "a", false));

        // An episode that opened with "needs you" never toasts again.
        assert!(claim_episode(&mut map, "b", true));
        assert!(!claim_episode(&mut map, "b", true));
        assert!(!claim_episode(&mut map, "b", false));
    }
}
