// Live hook channel: a tokio named-pipe server on `\\.\pipe\claude-dock`.
//
// The bundled helper connects as a client, writes one newline-delimited JSON
// envelope, and disconnects. We use the standard tokio accept pattern: hold one
// idle server instance waiting on `connect()`, and the moment a client attaches,
// hand that instance off to a task and immediately create the next instance.
// This keeps the common (serial) case BUSY-free; if two helpers connect at the
// same instant only one finds the idle instance and the loser gets
// ERROR_PIPE_BUSY, falling back to the event log — degraded, never lost.
//
// Security: default pipe DACL (creator + SYSTEM + Administrators). The helper
// runs as the same user as the tray, so the same-user grant is sufficient for
// v1. A tightened current-user-only DACL is a known follow-up.

use crate::ipc::process_event_line;
use crate::logging;
use crate::watcher::WatcherTx;
use tauri::{AppHandle, Runtime};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

pub const PIPE_NAME: &str = r"\\.\pipe\claude-dock";

/// Run the accept loop forever. Spawned once at startup; never returns under
/// normal operation. A fatal pipe-creation error logs and exits the loop (the
/// fallback event log still captures hook events in that degraded state).
pub async fn serve<R: Runtime>(app: AppHandle<R>, hook_tx: WatcherTx) {
    let mut server = match ServerOptions::new()
        .first_pipe_instance(true)
        .create(PIPE_NAME)
    {
        Ok(s) => {
            logging::log(&format!("hook IPC server listening on {PIPE_NAME}"));
            s
        }
        Err(e) => {
            logging::log(&format!(
                "FATAL: cannot create hook pipe {PIPE_NAME}: {e} (hooks will use the fallback log only)"
            ));
            return;
        }
    };

    loop {
        // Block until a helper connects.
        if let Err(e) = server.connect().await {
            logging::log(&format!("hook pipe connect error: {e}"));
            // Try to recover with a fresh instance.
            match ServerOptions::new().create(PIPE_NAME) {
                Ok(s) => server = s,
                Err(e) => {
                    logging::log(&format!("FATAL: cannot recreate hook pipe: {e}"));
                    return;
                }
            }
            continue;
        }

        // Take the connected instance and stand up the next one right away.
        let connected = server;
        server = match ServerOptions::new().create(PIPE_NAME) {
            Ok(s) => s,
            Err(e) => {
                logging::log(&format!("FATAL: cannot create next hook pipe instance: {e}"));
                // Still drain the client we already accepted before bailing.
                handle_client(connected, &app, &hook_tx).await;
                return;
            }
        };

        let app = app.clone();
        let hook_tx = hook_tx.clone();
        tauri::async_runtime::spawn(async move {
            handle_client(connected, &app, &hook_tx).await;
        });
    }
}

/// Read newline-delimited JSON envelopes from one connected client until EOF.
async fn handle_client<R: Runtime>(
    server: NamedPipeServer,
    app: &AppHandle<R>,
    hook_tx: &WatcherTx,
) {
    let mut reader = BufReader::new(server);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break, // client disconnected
            Ok(_) => {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    process_event_line(app, "PIPE", trimmed, hook_tx);
                }
            }
            Err(e) => {
                logging::log(&format!("hook pipe read error: {e}"));
                break;
            }
        }
    }
}
