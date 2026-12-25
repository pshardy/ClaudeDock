// Back/forward commands. The history lives in `crate::nav`. The panel's buttons
// and the mouse's back/forward buttons in both windows call these.

use crate::nav::{self, Direction, NavHistory, NavPayload};
use tauri::{AppHandle, State};

/// Goes to the previous or next visited session. Does nothing at the end of the
/// history. If Windows won't bring the window forward, the `nav-error` event
/// carries the message to the panel.
#[tauri::command]
pub fn nav_go(app: AppHandle, direction: Direction) {
    nav::go(&app, direction);
}

/// Seeds the panel's buttons on mount, with the same payload as `nav-update`.
#[tauri::command]
pub fn nav_state(history: State<'_, NavHistory>) -> NavPayload {
    history.payload()
}

/// Records a visit to dock terminal `id`, which the user just clicked into in
/// the terminal window. It matters after they went to an external window: the
/// terminal stayed selected, so clicking into it selects nothing.
///
/// The page reports clicks because the window's focus event can't be used. A
/// press of the mouse's back button also focuses the window, and recording that
/// as a visit would change the history just before the step back.
#[tauri::command]
pub fn nav_visit_terminal(app: AppHandle, id: String) {
    nav::visit_terminal(&app, &id);
}
