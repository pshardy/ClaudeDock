// `set_pin_mode` — set the dock's window-pinning behavior.
//
// Three modes (the title-bar control picks one):
//   "always" — always-on-top, unconditionally (classic pin).
//   "smart"  — always-on-top but yields below whichever window you're using
//              (see `win::topmost`).
//   "off"    — a normal window other windows can cover.
// The dock's HWND is captured once at startup, so this command just flips the
// backend state; the frontend owns persisting the choice (localStorage) and the
// pin icon.

/// Apply the pin mode. No-op (and ignored arg) off Windows, where there's no
/// z-order watcher.
#[tauri::command]
pub fn set_pin_mode(mode: String) {
    #[cfg(windows)]
    crate::win::topmost::set_mode(&mode);
    #[cfg(not(windows))]
    let _ = mode;
}
