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
//
// Most events are fire-and-forget. The one exception is a `PermissionRequest`
// for `ExitPlanMode`, which arrives with `expects_reply` set: the helper is
// blocked, and whatever we write back becomes the hook's stdout. That request
// gets two lines in return — an `ack` so the helper knows to keep waiting, then
// a `verdict` once the user answers in the plan window. We must always send the
// verdict; a request we accept and never answer leaves a Claude Code session
// stuck until its own deadline expires.

use crate::ipc::event_schema::{HookEvent, Reply};
use crate::ipc::process_event_line;
use crate::logging;
use crate::plan::{self, PlanManager, Verdict};
use crate::watcher::WatcherTx;
use tauri::{AppHandle, Manager, Runtime};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
                let trimmed = line.trim().to_string();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(req) = plan_request(app, &trimmed) {
                    serve_plan_request(reader.get_mut(), app, req).await;
                    continue;
                }
                process_event_line(app, "PIPE", &trimmed, hook_tx);
            }
            Err(e) => {
                logging::log(&format!("hook pipe read error: {e}"));
                break;
            }
        }
    }
}

/// One blocked helper waiting on a plan decision.
struct PlanRequest {
    request_id: String,
    info: plan::PlanInfo,
}

/// Is this line a plan decision we should intercept? `None` for everything else,
/// including a plan we decline to handle (a subagent's, or one with no text) —
/// those fall through to the ordinary event path and, because we send no reply,
/// the helper gives up and lets the terminal ask.
fn plan_request<R: Runtime>(app: &AppHandle<R>, line: &str) -> Option<PlanRequest> {
    let event: HookEvent = serde_json::from_str(line).ok()?;
    if !event.expects_reply || event.event != "PermissionRequest" {
        return None;
    }
    let request_id = event.request_id.clone()?;
    let info =
        plan::plan_info_from_payload(app, &event.payload, event.session_id.as_deref(), event.ts)?;
    Some(PlanRequest { request_id, info })
}

/// Ack, wait for the user, then answer. Bounded by `plan::dock_deadline()` so a
/// plan nobody looks at hands itself back to the terminal instead of blocking
/// the session forever.
async fn serve_plan_request<R: Runtime>(
    pipe: &mut NamedPipeServer,
    app: &AppHandle<R>,
    req: PlanRequest,
) {
    let Some(manager) = app.try_state::<PlanManager>() else {
        logging::log("PLAN request arrived before PlanManager was managed; passing through");
        return;
    };

    // Out of scope: answer straight away instead of opening a window. Sending the
    // verdict without an ack is deliberate — the helper takes a verdict at that
    // stage too, so the terminal prompt appears with no added delay.
    if let plan::ReviewDecision::No(why) = plan::should_review(app, &req.info.session_id) {
        logging::log(&format!(
            "PLAN skipped session={} ({why})",
            req.info.session_id
        ));
        let _ = write_reply(
            pipe,
            &Reply::Verdict {
                request_id: req.request_id.clone(),
                verdict: Verdict::Passthrough,
            },
        )
        .await;
        return;
    }

    let tool_use_id = req.info.tool_use_id.clone();
    let rx = manager.register(app, req.info);

    if let Err(e) = write_reply(
        pipe,
        &Reply::Ack {
            request_id: req.request_id.clone(),
        },
    )
    .await
    {
        // The helper is gone or the pipe broke. Take the plan back off screen
        // rather than leaving a card nobody can act on.
        logging::log(&format!("PLAN ack write failed for {tool_use_id}: {e}"));
        manager.dismiss(app, &tool_use_id);
        return;
    }

    let verdict = match tokio::time::timeout(plan::dock_deadline(), rx).await {
        Ok(Ok(v)) => v,
        // Sender dropped without a verdict — treat it exactly like "not my
        // decision" so the terminal asks.
        Ok(Err(_)) => Verdict::Passthrough,
        Err(_) => {
            logging::log(&format!(
                "PLAN {tool_use_id} not answered within the deadline; handing back to the terminal"
            ));
            manager.dismiss(app, &tool_use_id);
            Verdict::Passthrough
        }
    };

    if let Err(e) = write_reply(
        pipe,
        &Reply::Verdict {
            request_id: req.request_id.clone(),
            verdict,
        },
    )
    .await
    {
        logging::log(&format!("PLAN verdict write failed for {tool_use_id}: {e}"));
    }
}

async fn write_reply(pipe: &mut NamedPipeServer, reply: &Reply) -> std::io::Result<()> {
    let mut line = serde_json::to_string(reply)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    line.push('\n');
    pipe.write_all(line.as_bytes()).await?;
    pipe.flush().await
}
