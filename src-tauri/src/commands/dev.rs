// Dev-only webview self-heal.
//
// In debug builds the frontend is loaded from the Vite dev server (`devUrl`),
// not the embedded bundle. If that server is briefly unavailable — launched
// before Vite is ready, an HMR reconnect, or a Vite restart — WebView2 strands
// on its "can't reach this page" error and never retries on its own, so the
// panel stays dead until a full app restart.
//
// To recover automatically, the frontend pings `dev_heartbeat` every couple of
// seconds (dev only). lib.rs runs a watchdog (debug builds only) that reloads
// the webview when those pings stop — i.e. the page is stuck — so it self-heals
// the moment the dev server is back. Release builds embed the frontend, never
// hit this path, and the frontend skips the ping entirely.

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

fn last() -> &'static Mutex<Instant> {
    static HB: OnceLock<Mutex<Instant>> = OnceLock::new();
    HB.get_or_init(|| Mutex::new(Instant::now()))
}

/// Frontend liveness ping. Only the dev frontend calls this; harmless otherwise.
#[tauri::command]
pub fn dev_heartbeat() {
    touch_heartbeat();
}

/// Time since the last heartbeat (used by the watchdog in lib.rs). Debug-only —
/// the watchdog (its sole caller) is `#[cfg(debug_assertions)]`, so gating this
/// too keeps release builds warning-free.
#[cfg(debug_assertions)]
pub fn since_last_heartbeat() -> std::time::Duration {
    last().lock().map(|g| g.elapsed()).unwrap_or_default()
}

/// Reset the heartbeat clock — at startup and after a reload, to grant the page
/// a fresh grace window before the watchdog would reload it again.
pub fn touch_heartbeat() {
    if let Ok(mut g) = last().lock() {
        *g = Instant::now();
    }
}
