// The panel's [+] menu: folders Claude Code has been used in, newest first.
// Built on demand when the menu opens (see `crate::projects`), so nothing runs
// in the background to keep it fresh.

use crate::projects::RecentProject;
use tauri::AppHandle;

#[tauri::command]
pub fn recent_projects(app: AppHandle) -> Vec<RecentProject> {
    crate::projects::recent(&app)
}
