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
use crate::watcher::{short_cwd, HookSignal, RateWindow, UsageState, WatcherMsg, WatcherTx};
use event_schema::{HookEvent, SCHEMA_VERSION};
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Resolve paths, replay any buffered events, then start the live pipe server.
/// `hook_tx` feeds parsed events into the watcher actor for fusion. Returns
/// immediately; the pipe server runs on the Tauri async runtime.
pub fn start<R: Runtime>(app: AppHandle<R>, hook_tx: WatcherTx) {
    let claude_dir = match app.path().home_dir() {
        Ok(home) => home.join(".claude"),
        Err(e) => {
            logging::log(&format!(
                "hook ingestion disabled: cannot resolve home dir: {e}"
            ));
            return;
        }
    };
    let events_path = claude_dir.join("claude-dock-events.jsonl");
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

    // 1.5. Seed last-known account usage. Status ticks never hit the replay log
    // (they're ephemeral); instead the helper overwrites this one-line snapshot
    // with the newest report, so the usage strip isn't blank after a restart
    // when no session happens to be mid-turn. Routed through the normal handler
    // so it's parsed/gated exactly like a live event (its old `ts` rides along —
    // the panel shows it as stale rather than pretending it's current).
    let usage_line = std::fs::read_to_string(claude_dir.join("claude-dock-usage.json"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(line) = usage_line {
        process_event_line(&app, "SNAPSHOT", &line, &hook_tx);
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
            // Status (statusline) events carry account usage, not session
            // lifecycle: route to the actor's usage slot and stop. Quiet on
            // purpose — they tick every assistant message; the actor logs a
            // USAGE line only when the readings actually change.
            if event.event == "Status" {
                if let Some(usage) = parse_usage(&event) {
                    let _ = hook_tx.send(WatcherMsg::Usage(usage));
                }
                return;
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

/// Extract the account-usage readings from a Status event's payload — the
/// documented statusline shape: `rate_limits.{five_hour,seven_day}` each with
/// `used_percentage` (0–100) and `resets_at` (epoch seconds). `None` when the
/// payload has no usable window (API-key sessions get no `rate_limits` at all;
/// per the docs each window may also be independently absent).
fn parse_usage(event: &HookEvent) -> Option<UsageState> {
    let limits = event.payload.get("rate_limits")?;
    let window = |key: &str| -> Option<RateWindow> {
        let w = limits.get(key)?;
        Some(RateWindow {
            used_percentage: w.get("used_percentage").and_then(|v| v.as_f64())?,
            resets_at: w.get("resets_at").and_then(|v| v.as_i64()),
        })
    };
    let five_hour = window("five_hour");
    let seven_day = window("seven_day");
    if five_hour.is_none() && seven_day.is_none() {
        return None;
    }
    Some(UsageState {
        five_hour,
        seven_day,
        ts: event.ts,
        session_id: event.session_id.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status_event(payload: serde_json::Value) -> HookEvent {
        HookEvent {
            schema_version: SCHEMA_VERSION,
            ts: 1234,
            event: "Status".into(),
            session_id: Some("abc".into()),
            transcript_path: None,
            cwd: None,
            payload,
        }
    }

    #[test]
    fn parse_usage_reads_the_documented_statusline_shape() {
        // The exact shape from the statusline docs page.
        let e = status_event(serde_json::json!({
            "model": { "display_name": "Fable 5" },
            "rate_limits": {
                "five_hour": { "used_percentage": 23.5, "resets_at": 1738425600 },
                "seven_day": { "used_percentage": 41, "resets_at": 1738857600 }
            }
        }));
        let u = parse_usage(&e).expect("usable usage");
        assert_eq!(u.five_hour.as_ref().unwrap().used_percentage, 23.5);
        assert_eq!(u.five_hour.as_ref().unwrap().resets_at, Some(1738425600));
        // Integer percentages (41 vs 41.0) must parse too.
        assert_eq!(u.seven_day.as_ref().unwrap().used_percentage, 41.0);
        assert_eq!(u.ts, 1234);
        assert_eq!(u.session_id.as_deref(), Some("abc"));
    }

    #[test]
    fn parse_usage_tolerates_a_single_window() {
        let e = status_event(serde_json::json!({
            "rate_limits": { "five_hour": { "used_percentage": 7 } }
        }));
        let u = parse_usage(&e).expect("five_hour alone is usable");
        assert!(u.seven_day.is_none());
        assert_eq!(u.five_hour.unwrap().resets_at, None, "resets_at is optional");
    }

    #[test]
    fn parse_usage_rejects_missing_or_empty_rate_limits() {
        // API-key session: no rate_limits at all.
        assert!(parse_usage(&status_event(serde_json::json!({ "model": {} }))).is_none());
        // Present but empty / malformed windows.
        assert!(parse_usage(&status_event(serde_json::json!({ "rate_limits": {} }))).is_none());
        assert!(parse_usage(&status_event(
            serde_json::json!({ "rate_limits": { "five_hour": { "used_percentage": "n/a" } } })
        ))
        .is_none());
    }
}
