// Whether somebody uses this PC right now.
//
// The panel shows a pulsing dot beside each working session. An animation makes
// the graphics card draw the window for every frame of the screen, which can
// take more than 10% of an ordinary card. On a PC where nobody has used the
// mouse or the keyboard for a while, nobody sees it, so the panel stops it.
// That matters on a PC that is used from another one, where the card may be busy
// with a measurement.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Runtime};

/// How long without input until the user counts as away.
const AWAY_AFTER: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_secs(1);

static AWAY: AtomicBool = AtomicBool::new(false);

pub fn is_away() -> bool {
    AWAY.load(Ordering::Relaxed)
}

/// Tells the windows with `user-away` when the user leaves and comes back.
pub fn start<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    std::thread::spawn(move || loop {
        let away = since_input().is_some_and(|t| t >= AWAY_AFTER);
        if AWAY.swap(away, Ordering::Relaxed) != away {
            let _ = app.emit("user-away", away);
        }
        std::thread::sleep(LOOK_EVERY);
    });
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
