// Commands for the terminals of other PCs. The panel lists them, and the
// terminal window shows them. `term_select` selects one by its key. See
// `crate::remote`.

use crate::projects::RecentProject;
use crate::remote::client::{PcView, RemoteManager};
use crate::remote::proto::{Action, Outcome};
use crate::term::TermManager;
use std::time::{Duration, Instant};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Manager, State, Window};

/// All configured PCs with their terminals, as `remote-update` sends them.
#[tauri::command]
pub fn remote_list(mgr: State<'_, RemoteManager>) -> Vec<PcView> {
    mgr.list()
}

/// Streams a remote terminal into the terminal window. The channel gets the
/// text "clear" before each replay, and bytes otherwise.
#[tauri::command]
pub fn remote_attach(
    mgr: State<'_, RemoteManager>,
    pc: String,
    id: String,
    rows: u16,
    cols: u16,
    channel: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    mgr.attach(&pc, &id, (rows, cols), channel)
}

#[tauri::command]
pub fn remote_detach(mgr: State<'_, RemoteManager>, pc: String, id: String) -> Result<(), String> {
    mgr.detach(&pc, &id)
}

#[tauri::command]
pub fn remote_write(mgr: State<'_, RemoteManager>, pc: String, id: String, data: String) -> Result<(), String> {
    mgr.write(&pc, &id, &data)
}

#[tauri::command]
pub fn remote_resize(
    mgr: State<'_, RemoteManager>,
    pc: String,
    id: String,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    mgr.resize(&pc, &id, (rows, cols))
}

#[tauri::command]
pub fn remote_take_size(mgr: State<'_, RemoteManager>, pc: String, id: String) -> Result<(), String> {
    mgr.mark_used(&pc, &id)
}

/// Connects now instead of after the pause between attempts.
#[tauri::command]
pub fn remote_reconnect(mgr: State<'_, RemoteManager>, pc: String) -> Result<(), String> {
    mgr.reconnect(&pc)
}

/// This PC's name, as the panel shows it beside the other PCs.
#[tauri::command]
pub fn remote_this_pc() -> String {
    crate::remote::server::pc_name()
}

/// The command for a PC that is reached over SSH. The Settings window stores it.
#[tauri::command]
pub fn remote_ssh_command(host: String) -> Result<Vec<String>, String> {
    crate::remote::ssh_command(&host)
}

/// Asks the dock on `pc`, on a worker thread, because the answer can take
/// seconds.
async fn ask(app: AppHandle, pc: String, action: Action) -> Result<Outcome, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<RemoteManager>().ask(&pc, action))
        .await
        .map_err(|e| e.to_string())?
}

/// The folders that Claude Code was used in on that PC, newest first.
#[tauri::command]
pub async fn remote_folders(app: AppHandle, pc: String) -> Result<Vec<RecentProject>, String> {
    Ok(ask(app, pc, Action::Folders).await?.folders)
}

/// Opens a terminal in a folder of that PC and shows it here. With `resume`, it
/// continues that session.
#[tauri::command]
pub async fn remote_open(app: AppHandle, pc: String, cwd: String, resume: Option<String>) -> Result<(), String> {
    let opened = ask(app.clone(), pc.clone(), Action::Open { cwd, resume }).await?;
    let id = opened.terminal.ok_or("The dock there didn't open a terminal.")?;
    let key = crate::remote::view_key(&pc, &id);
    // The answer can come before the list that has the new terminal.
    let until = Instant::now() + Duration::from_secs(5);
    while !app.state::<RemoteManager>().contains(&key) && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    app.state::<TermManager>().select(&app, Some(key))
}

#[tauri::command]
pub async fn remote_close(app: AppHandle, pc: String, id: String) -> Result<(), String> {
    ask(app, pc, Action::Close { terminal: id }).await.map(|_| ())
}

/// Names a session and the terminal it runs in. An empty name goes back to the
/// automatic one.
#[tauri::command]
pub async fn remote_rename(
    app: AppHandle,
    pc: String,
    session: Option<String>,
    terminal: Option<String>,
    name: String,
) -> Result<(), String> {
    ask(app, pc, Action::Rename { session, terminal, name }).await.map(|_| ())
}

#[tauri::command]
pub async fn remote_mute(app: AppHandle, pc: String, sessions: Vec<String>, muted: bool) -> Result<(), String> {
    ask(app, pc, Action::Mute { sessions, muted }).await.map(|_| ())
}

/// Removes a session from "Recently ended".
#[tauri::command]
pub async fn remote_dismiss(app: AppHandle, pc: String, session: String) -> Result<(), String> {
    ask(app, pc, Action::Dismiss { session }).await.map(|_| ())
}

/// Shows the native menu of a session on another PC. `key` is
/// `SessionView::key`. Async for the same reason as `open_session_menu`.
#[tauri::command]
pub async fn remote_session_menu(app: AppHandle, window: Window, key: String) -> Result<(), String> {
    crate::menu::popup_remote_menu(&app, window, &key)
}
