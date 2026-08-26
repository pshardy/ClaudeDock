// `clipboard_has_image` — does the clipboard hold an image right now?
//
// The terminal's Ctrl+V asks this before deciding what to paste. Claude Code
// reads clipboard images itself (it shells out to PowerShell), so an image
// paste is really just the Alt+V keystroke; the frontend needs to know which of
// the two pastes to perform. Kept out of the clipboard-manager plugin on
// purpose: reading the image would copy the whole bitmap into the webview just
// to throw it away.

/// True when the clipboard holds a bitmap. False on any Win32 failure, and
/// always false off Windows.
#[tauri::command]
pub fn clipboard_has_image() -> bool {
    crate::win::clipboard_has_image()
}
