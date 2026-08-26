// `open_session_menu` — show a session row's context menu as a native popup.
//
// The panel calls this from the row's `contextmenu` handler instead of drawing
// a menu itself. See `crate::menu` for why the menu is native: an HTML menu
// cannot paint outside its own window, and the panel is too narrow to hold one.
//
// `async` is required, not cosmetic. Windows runs a popup menu in its own modal
// message loop, so `popup_session_menu` does not return until the menu closes.
// A sync Tauri command runs on the main thread, and blocking there would wedge
// the event loop; an async one runs on the async runtime, so only a worker
// waits.

use tauri::{AppHandle, Window};

/// Show the context menu for `session_id` at the cursor. Returns once the user
/// picks an item or dismisses the menu. Errors if the session has left the list
/// between the right-click and this call.
#[tauri::command]
pub async fn open_session_menu(
    app: AppHandle,
    window: Window,
    session_id: String,
) -> Result<(), String> {
    crate::menu::popup_session_menu(&app, window, &session_id)
}
