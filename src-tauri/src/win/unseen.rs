// Whether nobody can be looking at the panel: it is hidden or minimized, or
// nobody has used the mouse or the keyboard for a while.
//
// The panel shows a pulsing dot beside each working session, which costs a little
// of the graphics card. While the panel is unseen, the dots stand still, and it
// doesn't measure how busy a PC is. That matters on a PC that is used from
// another one, where the card may be busy with a measurement. The page can't tell
// by itself: WebView2 goes on drawing a hidden window.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// How long without input until the user counts as away. Somebody may watch the
/// panel for a few minutes without touching anything.
const AWAY_AFTER: Duration = Duration::from_secs(5 * 60);
const LOOK_EVERY: Duration = Duration::from_secs(1);

static UNSEEN: AtomicBool = AtomicBool::new(false);

pub fn is_unseen() -> bool {
    UNSEEN.load(Ordering::Relaxed)
}

/// Tells the panel with `panel-unseen` about each change.
pub fn start<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    std::thread::spawn(move || loop {
        let unseen = !is_shown(&app) || since_input().is_some_and(|t| t >= AWAY_AFTER);
        if UNSEEN.swap(unseen, Ordering::Relaxed) != unseen {
            let _ = app.emit("panel-unseen", unseen);
        }
        std::thread::sleep(LOOK_EVERY);
    });
}

fn is_shown<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.get_webview_window("main")
        .is_some_and(|w| w.is_visible().unwrap_or(true) && !w.is_minimized().unwrap_or(false))
}

/// How long ago the user last moved the mouse or pressed a key.
#[cfg(windows)]
fn since_input() -> Option<Duration> {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: `cbSize` holds the size of the structure, as required.
    unsafe {
        if !GetLastInputInfo(&mut last).as_bool() {
            return None;
        }
        // Both count milliseconds since the start in 32 bits and wrap together.
        Some(Duration::from_millis(u64::from(GetTickCount().wrapping_sub(last.dwTime))))
    }
}

#[cfg(not(windows))]
fn since_input() -> Option<Duration> {
    None
}
