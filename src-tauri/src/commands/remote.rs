// Commands for the terminals of other PCs. The panel lists them, and the
// terminal window shows them. `term_select` selects one by its key. See
// `crate::remote`.

use crate::remote::client::{PcView, RemoteManager};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::State;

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
