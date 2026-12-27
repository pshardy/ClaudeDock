// `open_group_menu` — show a repo group heading's context menu as a native popup.
//
// The companion to `open_session_menu`, and native for the same reason: an HTML
// menu cannot paint outside its own window, and the panel is too narrow to hold
// one. `async` is required for the same reason too — Windows runs a popup in its
// own modal message loop, so this does not return until the menu closes, and
// that block has to land on a worker thread rather than the event loop.
//
// The panel passes the session ids the heading covers. It is the side that knows
// which sessions a group holds and which ones the "hide SDK sessions" setting
// keeps off screen, so passing them is what guarantees the menu acts on exactly
// the rows the user can see. `label` and `renamed` come from the panel for the
// same reason: group names are panel state and the backend stores none.
// `remote_keys` names the sessions on other PCs, by `SessionView::key`.

use tauri::{AppHandle, Window};

/// Show the context menu for one repo group at the cursor. Returns once the user
/// picks an item or dismisses the menu. Errors if every session named has left
/// the list between the right-click and this call.
#[tauri::command]
pub async fn open_group_menu(
    app: AppHandle,
    window: Window,
    group_key: String,
    label: String,
    renamed: bool,
    session_ids: Vec<String>,
    remote_keys: Option<Vec<String>>,
) -> Result<(), String> {
    let remote_keys = remote_keys.unwrap_or_default();
    crate::menu::popup_group_menu(&app, window, &group_key, &label, renamed, session_ids, remote_keys)
}
