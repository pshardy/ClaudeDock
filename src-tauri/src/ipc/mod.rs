// Phase 1b: hook event ingestion.
//
// Two sources feed one handler (`process_event_line`):
//   - PIPE   — live events over `\\.\pipe\claude-dock` while the tray runs.
//   - REPLAY — events the helper buffered to ~/.claude/claude-dock-events.jsonl
//              while the tray was down, read once at startup.
//
// For now the handler logs and re-emits each event. Fusing hook-derived state
// into the watcher's SessionSnapshot map (so IDE-hosted sessions that omit
// `status` show real activity) is the next increment; the Phase 1b gate is just
// "events appear in debug.log with the right fields, low latency".

pub mod event_schema;
mod event_log;
#[cfg(windows)]
mod named_pipe;

use crate::logging;
use crate::watcher::{short_cwd, HookSignal, WatcherMsg, WatcherTx};
use event_schema::{HookEvent, SCHEMA_VERSION};
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Resolve paths, replay any buffered events, then start the live pipe server.
/// `hook_tx` feeds parsed events into the watcher actor for fusion. Returns
/// immediately; the pipe server runs on the Tauri async runtime.
pub fn start<R: Runtime>(app: AppHandle<R>, hook_tx: WatcherTx) {
    let events_path = match app.path().home_dir() {
        Ok(home) => home.join(".claude").join("claude-dock-events.jsonl"),
        Err(e) => {
            logging::log(&format!(
                "hook ingestion disabled: cannot resolve home dir: {e}"
            ));
            return;
        }
    };
    let offset_path = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("hook-replay.offset");

    // 1. Replay whatever buffered while we were down.
    let buffered = event_log::take_new_lines(&events_path, &offset_path);
    if !buffered.is_empty() {
        logging::log(&format!(
            "replaying {} buffered hook event(s) from {}",
            buffered.len(),
            events_path.display()
        ));
        for line in buffered {
            process_event_line(&app, "REPLAY", &line, &hook_tx);
        }
    }

    // 2. Live pipe server (Windows only).
    #[cfg(windows)]
    {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            named_pipe::serve(app, hook_tx).await;
        });
    }

    #[cfg(not(windows))]
    {
        let _ = (&app, &hook_tx);
        logging::log("hook pipe server not started (non-Windows build)");
    }
}

/// Parse one JSON envelope line and surface it. `source` is the channel tag
/// ("PIPE" / "REPLAY") for the log. Unparseable lines are logged, not dropped
/// silently, so schema drift is visible.
pub(crate) fn process_event_line<R: Runtime>(
    app: &AppHandle<R>,
    source: &str,
    line: &str,
    hook_tx: &WatcherTx,
) {
    match serde_json::from_str::<HookEvent>(line) {
        Ok(event) => {
            // Drift tripwire: a helper built against a newer envelope than this
            // tray. We still process it (fields are tolerant), but flag it once.
            if event.schema_version != SCHEMA_VERSION {
                logging::log(&format!(
                    "HOOK[{source}] WARN schema mismatch: event v{} vs expected v{SCHEMA_VERSION}",
                    event.schema_version
                ));
            }
            let cwd = event
                .cwd
                .as_deref()
                .map(short_cwd)
                .unwrap_or_else(|| "?".to_string());
            logging::log(&format!(
                "HOOK[{source}] v{} event={} session={} cwd={}",
                event.schema_version,
                event.event,
                event.session_id.as_deref().unwrap_or("?"),
                cwd,
            ));
            // Phase 3 consumes this; harmless now.
            let _ = app.emit("hook-event", &event);

            // Feed the watcher actor so IDE-hosted sessions (which never write
            // `status`) get real activity. Needs a session_id to join on; an
            // event without one can't be fused, only logged above.
            if let Some(session_id) = event.session_id.clone() {
                // tool_name lives in the raw payload (PreToolUse/PostToolUse only);
                // the actor uses it to tell a blocking question from ordinary work.
                let tool_name = event
                    .payload
                    .get("tool_name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let _ = hook_tx.send(WatcherMsg::Hook(HookSignal {
                    session_id,
                    event: event.event.clone(),
                    ts: event.ts,
                    tool_name,
                }));
            }
        }
        Err(e) => {
            let preview: String = line.chars().take(200).collect();
            logging::log(&format!("HOOK[{source}] unparseable event ({e}): {preview}"));
        }
    }
}
