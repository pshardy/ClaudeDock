// Decide whether a "waiting" transition should raise a native toast, and raise
// it. Three suppression gates, all logged:
//   0. muted      — the user muted notifications for this session.
//   1. foreground — the hosting IDE window is already the active window.
//   2. debounce   — we already fired for this session within DEBOUNCE.

use crate::logging;
use crate::watcher::{short_cwd, SessionSnapshot};
use crate::win;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Runtime};

/// Don't re-toast the same session more often than this.
const DEBOUNCE: Duration = Duration::from_secs(5);

/// session_id -> last time we fired a toast for it.
fn last_fired() -> &'static Mutex<HashMap<String, Instant>> {
    static LAST_FIRED: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    LAST_FIRED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A session just entered the Waiting state. Fire a toast unless suppressed.
pub fn on_waiting<R: Runtime>(app: &AppHandle<R>, snap: &SessionSnapshot) {
    let sid = &snap.session_id;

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

    // Gate 2: debounce identical notifications per session.
    {
        let mut map = last_fired().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(prev) = map.get(sid) {
            if prev.elapsed() < DEBOUNCE {
                logging::log(&format!(
                    "SUPPRESS notify session={sid} reason=debounce (<{}s)",
                    DEBOUNCE.as_secs()
                ));
                return;
            }
        }
        map.insert(sid.clone(), Instant::now());
    }

    // Fire. Prefer the resolved IDE label; fall back to the entrypoint host.
    let host = snap
        .ide
        .as_ref()
        .map(|w| w.host.clone())
        .unwrap_or_else(|| snap.host.clone());
    let location = short_cwd(&snap.cwd);
    let title = format!("Claude needs input — {host}");
    let body = format!("{location} is waiting for your response.");

    match super::toast(app, sid, &title, &body) {
        Ok(()) => logging::log(&format!("NOTIFY session={sid} host={host} ({location})")),
        Err(e) => logging::log(&format!("NOTIFY failed session={sid}: {e}")),
    }
}
