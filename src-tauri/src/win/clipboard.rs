// Does the clipboard hold a bitmap?
//
// Answered without decoding it. `IsClipboardFormatAvailable` is a cheap format
// probe, so Ctrl+V in a terminal pane does not pay to copy a 4K screenshot out
// of the clipboard just to learn that it is an image. CF_DIB covers screenshots
// (Win+Shift+S) and browser copies; CF_BITMAP catches the rest.
//
// The caller only needs to know whether to hand Claude Code an Alt+V keystroke
// — Claude reads the clipboard itself, via PowerShell, so no image bytes ever
// cross the PTY.

use std::thread::sleep;
use std::time::Duration;

use windows::Win32::System::DataExchange::{
    CloseClipboard, IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::Ole::{CF_BITMAP, CF_DIB};

/// True when the clipboard currently holds an image.
///
/// Only one process may hold the clipboard open at a time, and clipboard-manager
/// utilities grab it briefly on every copy. We retry a few times, then give up
/// and report `false`: a missed paste is a better failure than a blocked one.
pub fn has_image() -> bool {
    for attempt in 0..3 {
        if attempt > 0 {
            sleep(Duration::from_millis(10));
        }
        if unsafe { OpenClipboard(None) }.is_err() {
            continue;
        }
        let found = [CF_DIB, CF_BITMAP]
            .iter()
            .any(|f| unsafe { IsClipboardFormatAvailable(f.0 as u32) }.is_ok());
        let _ = unsafe { CloseClipboard() };
        return found;
    }
    false
}
