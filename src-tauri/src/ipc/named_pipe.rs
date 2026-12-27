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
// v1. A tightened current-user-only DACL is a known follow-up. The control
// requests below let a client open a shell that runs a command line, so this
// grant is what limits who can do that. Other ordinary users only get read
// access, and the pipe's default integrity label blocks writes from
// low-integrity (sandboxed) processes. A client therefore gains nothing that
// code running as the same user could not already do.
//
// The pipe carries three kinds of traffic:
//
// 1. Hook events, which are fire-and-forget: one line in, nothing back.
// 2. Plan approval. A `PermissionRequest` for `ExitPlanMode` arrives with
//    `expects_reply` set: the helper is blocked, and whatever we write back
//    becomes the hook's stdout. That request gets two lines in return — an
//    `ack` so the helper knows to keep waiting, then a `verdict` once the user
//    answers in the plan window. We must always send the verdict; a request we
//    accept and never answer leaves a Claude Code session stuck until its own
//    deadline expires.
// 3. Control requests: a JSON object with an `op` key, such as `term_open`.
//    Each gets exactly one reply line (see `ipc::control` and
//    docs/terminal-api.md). A client may send several on one connection.

use crate::ipc::control;
use crate::ipc::event_schema::{HookEvent, Reply};
use crate::ipc::process_event_line;
use crate::logging;
use crate::plan::{self, PlanManager, Verdict};
use crate::watcher::WatcherTx;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::task::Poll;
use tauri::{AppHandle, Manager, Runtime};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader, ReadBuf};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::oneshot;

/// The dock's named pipe, for hook events and control requests. A debug build
/// serves its own pipe, so it can run beside a release build without taking
/// some of the release build's connections. Keep in step with the helpers in
/// src/bin, which repeat this name.
#[cfg(not(debug_assertions))]
pub const PIPE_NAME: &str = r"\\.\pipe\claude-dock";
#[cfg(debug_assertions)]
pub const PIPE_NAME: &str = r"\\.\pipe\claude-dock-dev";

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
                if let Some(request) = control::parse_line(&trimmed) {
                    let reply = control::handle(app, request).await;
                    if let Err(e) = write_reply(reader.get_mut(), &reply).await {
                        // The client went away before reading its answer. The
                        // request itself has already been carried out.
                        logging::log(&format!("control reply write failed: {e}"));
                        break;
                    }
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

/// Ack, wait for the user, then answer. The wait has no deadline. See
/// `verdict_or_hangup` for the one thing besides an answer that ends it.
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
    let session_id = req.info.session_id.clone();
    let mut rx = manager.register(app, req.info);
    // The terminal may have come on screen on another PC since the check above.
    // That takes down only the plans it finds registered. The receiver gets the
    // passthrough, so the reply below still goes out in order.
    if !plan::should_review(app, &session_id).is_yes() {
        manager.dismiss(app, &tool_use_id);
    }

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

    let Some(verdict) = verdict_or_hangup(pipe, &mut rx).await else {
        // Nobody is left to answer, so take the card down. The passthrough that
        // `dismiss` sends lands in `rx`, which nothing reads any more.
        logging::log(&format!(
            "PLAN {tool_use_id}: the hook helper went away before an answer; taking the plan down"
        ));
        manager.dismiss(app, &tool_use_id);
        return;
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

/// Wait for the user's verdict, or for the helper to go away first. Returns
/// `None` when the helper went away.
///
/// The helper goes away when Claude Code kills it. That happens when the user
/// presses Esc in the terminal, when the session closes, or when the hook's own
/// timeout (`hooks::timeout_for`) expires. The helper writes nothing after its
/// request line, so a read that completes with no bytes, or fails, means the
/// client end of the pipe has closed.
///
/// A sender dropped without a verdict counts as `Passthrough`, so the terminal
/// asks as usual.
async fn verdict_or_hangup(
    pipe: &mut NamedPipeServer,
    rx: &mut oneshot::Receiver<Verdict>,
) -> Option<Verdict> {
    let mut probe = [0u8; 64];
    poll_fn(|cx| {
        if let Poll::Ready(v) = Pin::new(&mut *rx).poll(cx) {
            return Poll::Ready(Some(v.unwrap_or(Verdict::Passthrough)));
        }
        loop {
            let mut buf = ReadBuf::new(&mut probe);
            match Pin::new(&mut *pipe).poll_read(cx, &mut buf) {
                // Bytes the protocol does not define. Ignore them and keep watching.
                Poll::Ready(Ok(())) if !buf.filled().is_empty() => continue,
                Poll::Ready(_) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    })
    .await
}

/// Write one reply as a single JSON line: a plan `Reply` or a control
/// `control::Reply`.
async fn write_reply<T: serde::Serialize>(pipe: &mut NamedPipeServer, reply: &T) -> std::io::Result<()> {
    let mut line = serde_json::to_string(reply)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    line.push('\n');
    pipe.write_all(line.as_bytes()).await?;
    pipe.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

    /// A connected server and client on a pipe name no other test or running
    /// dock uses.
    async fn connected_pair(tag: &str) -> (NamedPipeServer, NamedPipeClient) {
        let name = format!(r"\\.\pipe\claude-dock-test-{}-{tag}", std::process::id());
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)
            .unwrap();
        let client = ClientOptions::new().open(&name).unwrap();
        server.connect().await.unwrap();
        (server, client)
    }

    /// The deadline is gone, so a helper that Claude Code kills (Esc, session
    /// closed) is the only thing that takes an unanswered card down. If this
    /// stops working, those cards stay on screen with nobody to answer.
    #[test]
    fn a_helper_that_disconnects_ends_the_wait() {
        tauri::async_runtime::block_on(async {
            let (mut server, client) = connected_pair("hangup").await;
            let (_tx, mut rx) = oneshot::channel::<Verdict>();
            drop(client);
            let got = tokio::time::timeout(
                Duration::from_secs(5),
                verdict_or_hangup(&mut server, &mut rx),
            )
            .await
            .expect("the disconnect was not noticed");
            assert!(got.is_none());
        });
    }

    #[test]
    fn a_verdict_ends_the_wait_while_the_helper_is_connected() {
        tauri::async_runtime::block_on(async {
            let (mut server, _client) = connected_pair("verdict").await;
            let (tx, mut rx) = oneshot::channel::<Verdict>();
            tx.send(Verdict::Deny { message: None }).unwrap();
            let got = tokio::time::timeout(
                Duration::from_secs(5),
                verdict_or_hangup(&mut server, &mut rx),
            )
            .await
            .expect("the verdict was not seen");
            assert!(matches!(got, Some(Verdict::Deny { .. })));
        });
    }

    /// A plan cleared without a verdict must still answer the helper, with the
    /// answer that lets the terminal ask.
    #[test]
    fn a_dropped_sender_counts_as_passthrough() {
        tauri::async_runtime::block_on(async {
            let (mut server, _client) = connected_pair("dropped").await;
            let (tx, mut rx) = oneshot::channel::<Verdict>();
            drop(tx);
            let got = verdict_or_hangup(&mut server, &mut rx).await;
            assert!(matches!(got, Some(Verdict::Passthrough)));
        });
    }
}
