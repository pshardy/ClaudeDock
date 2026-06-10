// Embedded-terminal commands: thin wrappers over `term::TermManager`. Both
// webviews call these — the panel for create/close/select, the viewport for
// write/resize/attach. All real work (PTY lifecycle, placement, emits) lives
// in the term module; commands just express the intent.

use crate::term::{ShellPids, TermInfo, TermManager, TerminalsPayload};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, State};

/// Spawn a new dock terminal in `cwd`. `run_claude` (default true) types
/// `claude` into the fresh shell — the user's launch, not an app AI call.
#[tauri::command]
pub fn term_create(
    app: AppHandle,
    mgr: State<'_, TermManager>,
    pids: State<'_, ShellPids>,
    cwd: String,
    run_claude: Option<bool>,
) -> Result<TermInfo, String> {
    mgr.create(&app, pids.inner(), &cwd, run_claude.unwrap_or(true))
}

#[tauri::command]
pub fn term_close(
    app: AppHandle,
    mgr: State<'_, TermManager>,
    pids: State<'_, ShellPids>,
    id: String,
) -> Result<(), String> {
    mgr.close(&app, pids.inner(), &id)
}

#[tauri::command]
pub fn term_write(mgr: State<'_, TermManager>, id: String, data: String) -> Result<(), String> {
    mgr.write(&id, &data)
}

#[tauri::command]
pub fn term_resize(
    mgr: State<'_, TermManager>,
    id: String,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    mgr.resize(&id, rows, cols)
}

/// Bind the viewport's output channel for one terminal. The ring-buffer
/// backlog arrives as the first message, then live bytes.
#[tauri::command]
pub fn term_attach(
    mgr: State<'_, TermManager>,
    id: String,
    channel: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    mgr.attach(&id, channel)
}

/// Select a terminal (shows + positions the viewport) or pass null to hide it.
#[tauri::command]
pub fn term_select(
    app: AppHandle,
    mgr: State<'_, TermManager>,
    id: Option<String>,
) -> Result<(), String> {
    mgr.select(&app, id)
}

#[tauri::command]
pub fn term_rename(
    app: AppHandle,
    mgr: State<'_, TermManager>,
    id: String,
    title: String,
) -> Result<(), String> {
    mgr.rename(&app, &id, &title)
}

/// Seed both webviews on mount — same payload shape as `terminals-update`.
#[tauri::command]
pub fn term_list(mgr: State<'_, TermManager>) -> TerminalsPayload {
    mgr.payload()
}
