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
// Terminal control requests from scripts and sessions (docs/terminal-api.md).
// They arrive on the named pipe, so the module is Windows-only like it.
#[cfg(windows)]
pub mod control;
mod event_log;
#[cfg(windows)]
mod named_pipe;
#[cfg(windows)]
pub(crate) use named_pipe::PIPE_NAME;

use crate::logging;
use crate::watcher::{
    short_cwd, summarize, HookSignal, RateWindow, SessionStatus, UsageState, WatcherMsg, WatcherTx,
};
use event_schema::{HookEvent, SCHEMA_VERSION};
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Resolve paths, replay any buffered events, then start the live pipe server.
/// `hook_tx` feeds parsed events into the watcher actor for fusion. Returns
/// immediately; the pipe server runs on the Tauri async runtime.
pub fn start<R: Runtime>(app: AppHandle<R>, hook_tx: WatcherTx) {
    let Some(claude_dir) = crate::paths::claude_dir(&app) else {
        logging::log("hook ingestion disabled: cannot resolve the Claude config dir");
        return;
    };
    let events_path = claude_dir.join(crate::devbuild::EVENTS_FILE);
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
            // Status (statusline) events carry account usage + per-session
            // model/context readings, not session lifecycle: route both to the
            // actor and stop. Quiet on purpose — they tick every assistant
            // message; the actor logs USAGE/STATUS lines only on real change.
            if event.event == "Status" {
                if let Some(usage) = parse_usage(&event) {
                    let _ = hook_tx.send(WatcherMsg::Usage(usage));
                }
                if let Some(status) = parse_session_status(&event) {
                    let _ = hook_tx.send(WatcherMsg::SessionStatus(status));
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

            // A plan on screen is only valid until the session moves past it.
            // The rejection path in particular produces no `PostToolUse`, so the
            // turn ending is what tells us to take the card down.
            if let Some(session_id) = event.session_id.as_deref() {
                if plan_is_settled_by(&event) {
                    if let Some(manager) = app.try_state::<crate::plan::PlanManager>() {
                        manager.clear_session(app, session_id);
                    }
                }
            }

            // Feed the watcher actor so IDE-hosted sessions (which never write
            // `status`) get real activity. Needs a session_id to join on; an
            // event without one can't be fused, only logged above.
            if let Some(session_id) = event.session_id.clone() {
                if is_idle_nag(&event) {
                    return;
                }
                // A prompt can carry a pasted image and a tool call can return
                // one. Either way the transcript is about to gain a record, so
                // the media strip reads it now instead of on its next tick.
                if matches!(event.event.as_str(), "UserPromptSubmit" | "PostToolUse") {
                    if let Some(media) = app.try_state::<crate::media::MediaTx>() {
                        media.nudge(&session_id, event.transcript_path.as_deref());
                    }
                }
                // tool_name lives in the raw payload (PreToolUse/PostToolUse only);
                // the actor uses it to tell a blocking question from ordinary work.
                let tool_name = event
                    .payload
                    .get("tool_name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                // agent_id is present only on tool events fired from inside a
                // subagent — the actor's active-agent counter keys off it.
                let agent_id = event
                    .payload
                    .get("agent_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let detail = signal_detail(&event, tool_name.as_deref());
                // Turn-end only: did this stop leave a background task running? The
                // Stop hook carries `transcript_path`, so we answer at the exact
                // turn-end instant and let the actor show `Background` (and stay
                // silent) instead of the latch's "done — your move" toast. Every
                // other event leaves the actor's stored flag untouched (`None`).
                let bg_outstanding = (event.event == "Stop").then(|| {
                    event
                        .transcript_path
                        .as_deref()
                        .map(|p| {
                            crate::watcher::jsonl_infer::outstanding_background(
                                std::path::Path::new(p),
                            )
                        })
                        .unwrap_or(false)
                });
                let _ = hook_tx.send(WatcherMsg::Hook(HookSignal {
                    session_id,
                    event: event.event.clone(),
                    ts: event.ts,
                    tool_name,
                    detail,
                    agent_id,
                    bg_outstanding,
                    replayed: source == "REPLAY",
                }));
            }
        }
        Err(e) => {
            let preview: String = line.chars().take(200).collect();
            logging::log(&format!("HOOK[{source}] unparseable event ({e}): {preview}"));
        }
    }
}

/// Whether `event` is Claude Code's idle nag: the `Notification` with type
/// `idle_prompt` ("Claude is waiting for your input") that it sends about 60
/// seconds after a turn ends. The nag is not forwarded to the watcher actor.
/// If it were, it would assert `Waiting`, and the session would read "Needs you"
/// until the next prompt, even after you had looked at it.
///
/// For CLI, dock and IDE sessions, a turn that ends with a `Stop` hook while you
/// aren't looking is still flagged by the actor's done-latch, which clears once
/// you attend the session. Two cases lose the flag the nag used to give: a turn
/// that ends without `Stop` (one interrupted with Esc), and Desktop/SDK sessions,
/// which have no latch. Neither needs the user, so both read Idle.
fn is_idle_nag(event: &event_schema::HookEvent) -> bool {
    event.event == "Notification"
        && event.payload.get("notification_type").and_then(|v| v.as_str()) == Some("idle_prompt")
}

/// Whether a prompt was written by a program: a message from another agent, a
/// background task's notification, or the output of a command. Claude Code
/// submits those the same way as what the user types. Shown as a session's task,
/// one would be a piece of markup.
pub fn is_machine_text(prompt: &str) -> bool {
    const STARTS: [&str; 7] = [
        "<agent-message",
        "<cross-session-message",
        "<task-notification",
        "<local-command-",
        "<bash-",
        "<system-reminder",
        "Another Claude session sent a message",
    ];
    let prompt = prompt.trim_start();
    STARTS.iter().any(|start| prompt.starts_with(start))
}

/// The human-readable text a hook carries, per event — what the user asked,
/// what Claude needs or just said, the question being posed, or why a session
/// ended. Field names verified against live captured payloads (2026-06-09).
/// Summarized to one bounded line here so the snapshot never carries full text.
fn signal_detail(event: &event_schema::HookEvent, tool_name: Option<&str>) -> Option<String> {
    let p = &event.payload;
    let text = |key: &str| p.get(key).and_then(|v| v.as_str());
    match event.event.as_str() {
        "UserPromptSubmit" => text("prompt").filter(|s| !is_machine_text(s)).and_then(|s| summarize(s, 160)),
        // Permission requests and the other notification types pass through
        // verbatim. The idle nag never gets here (see `is_idle_nag`).
        "Notification" => text("message").and_then(|s| summarize(s, 160)),
        "Stop" => text("last_assistant_message").and_then(|s| summarize(s, 160)),
        // clear / prompt_input_exit / other — shown on the tombstone.
        "SessionEnd" => text("reason").and_then(|s| summarize(s, 40)),
        // Blocking tools: surface WHAT is being asked, not just that something is.
        "PreToolUse" => match tool_name {
            Some("AskUserQuestion") => p
                .pointer("/tool_input/questions/0/question")
                .and_then(|v| v.as_str())
                .and_then(|s| summarize(s, 160))
                .or(Some("Asking you a question".into())),
            // The whole plan rides along in `tool_input.plan`; its first
            // heading says far more on a one-line row than a fixed label.
            Some("ExitPlanMode") => p
                .pointer("/tool_input/plan")
                .and_then(|v| v.as_str())
                .map(crate::plan::plan_title)
                .and_then(|s| summarize(&s, 160))
                .or(Some("Plan ready for review".into())),
            _ => None,
        },
        _ => None,
    }
}

/// Has the session moved past whatever plan we were holding? Approval produces
/// a `PostToolUse` for `ExitPlanMode`; rejection produces none at all, so the
/// end of the turn (`Stop`), the next prompt, or the session ending each also
/// count. Any of them means the card on screen is stale.
fn plan_is_settled_by(event: &event_schema::HookEvent) -> bool {
    match event.event.as_str() {
        "Stop" | "UserPromptSubmit" | "SessionEnd" => true,
        "PostToolUse" => {
            event.payload.get("tool_name").and_then(|v| v.as_str()) == Some("ExitPlanMode")
        }
        _ => false,
    }
}

/// Per-session readings on the same statusline payload: the model the session
/// runs and how full its context window is. Independent of `rate_limits`, so
/// API-key sessions (no quota) still report model + context.
fn parse_session_status(event: &event_schema::HookEvent) -> Option<SessionStatus> {
    let session_id = event.session_id.clone()?;
    let model = event
        .payload
        .pointer("/model/display_name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let context_pct = event
        .payload
        .pointer("/context_window/used_percentage")
        .and_then(|v| v.as_f64());
    if model.is_none() && context_pct.is_none() {
        return None;
    }
    Some(SessionStatus {
        session_id,
        model,
        context_pct,
        ts: event.ts,
    })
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
        fable: None, // not in the status-line payload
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
            expects_reply: false,
            request_id: None,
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

    #[test]
    fn parse_session_status_reads_model_and_context() {
        // The real statusline shape (captured 2026-06-09).
        let e = status_event(serde_json::json!({
            "model": { "display_name": "Fable 5", "id": "claude-fable-5[1m]" },
            "context_window": { "used_percentage": 5, "remaining_percentage": 95 },
            "rate_limits": { "five_hour": { "used_percentage": 75 } }
        }));
        let s = parse_session_status(&e).expect("usable status");
        assert_eq!(s.session_id, "abc");
        assert_eq!(s.model.as_deref(), Some("Fable 5"));
        assert_eq!(s.context_pct, Some(5.0));
        // Either reading alone is still usable; neither is not.
        let only_model = status_event(serde_json::json!({ "model": { "display_name": "X" } }));
        assert!(parse_session_status(&only_model).is_some());
        assert!(parse_session_status(&status_event(serde_json::json!({ "cost": {} }))).is_none());
    }

    fn hook_event(event: &str, payload: serde_json::Value) -> HookEvent {
        HookEvent {
            schema_version: SCHEMA_VERSION,
            ts: 1,
            event: event.into(),
            session_id: Some("abc".into()),
            transcript_path: None,
            cwd: None,
            payload,
            expects_reply: false,
            request_id: None,
        }
    }

    #[test]
    fn signal_detail_extracts_the_event_specific_text() {
        // Field names per live captured payloads.
        let prompt = hook_event(
            "UserPromptSubmit",
            serde_json::json!({ "prompt": "fix the bug\nand more context" }),
        );
        assert_eq!(
            signal_detail(&prompt, None).as_deref(),
            Some("fix the bug"),
            "first line only"
        );
        for machine in ["<agent-message from=\"a1\">\nDone.</agent-message>", "\n<task-notification>x"] {
            let event = hook_event("UserPromptSubmit", serde_json::json!({ "prompt": machine }));
            assert_eq!(signal_detail(&event, None), None, "{machine}");
        }
        let notif = hook_event(
            "Notification",
            serde_json::json!({
                "message": "Claude needs your permission to use Bash",
                "notification_type": "permission_request"
            }),
        );
        assert_eq!(
            signal_detail(&notif, None).as_deref(),
            Some("Claude needs your permission to use Bash")
        );
        let stop = hook_event(
            "Stop",
            serde_json::json!({ "last_assistant_message": "Committed as f235c1d." }),
        );
        assert_eq!(signal_detail(&stop, None).as_deref(), Some("Committed as f235c1d."));
        let end = hook_event("SessionEnd", serde_json::json!({ "reason": "clear" }));
        assert_eq!(signal_detail(&end, None).as_deref(), Some("clear"));
    }

    #[test]
    fn is_idle_nag_matches_only_the_idle_prompt_notification() {
        let notif = |kind: &str| {
            hook_event(
                "Notification",
                serde_json::json!({ "message": "m", "notification_type": kind }),
            )
        };
        assert!(is_idle_nag(&notif("idle_prompt")));
        assert!(!is_idle_nag(&notif("permission_prompt")));
        assert!(!is_idle_nag(&hook_event("Notification", serde_json::json!({ "message": "m" }))));
        assert!(!is_idle_nag(&hook_event(
            "Stop",
            serde_json::json!({ "notification_type": "idle_prompt" })
        )));
    }

    #[test]
    fn signal_detail_surfaces_blocking_tools_but_not_ordinary_work() {
        let ask = hook_event(
            "PreToolUse",
            serde_json::json!({
                "tool_name": "AskUserQuestion",
                "tool_input": { "questions": [{ "question": "Which auth method?" }] }
            }),
        );
        assert_eq!(
            signal_detail(&ask, Some("AskUserQuestion")).as_deref(),
            Some("Which auth method?")
        );
        // Malformed/missing question still labels the wait.
        let ask_bare = hook_event(
            "PreToolUse",
            serde_json::json!({ "tool_name": "AskUserQuestion" }),
        );
        assert_eq!(
            signal_detail(&ask_bare, Some("AskUserQuestion")).as_deref(),
            Some("Asking you a question")
        );
        let plan = hook_event("PreToolUse", serde_json::json!({ "tool_name": "ExitPlanMode" }));
        assert_eq!(
            signal_detail(&plan, Some("ExitPlanMode")).as_deref(),
            Some("Plan ready for review")
        );
        // Ordinary tools and unhandled events carry no detail.
        let bash = hook_event("PreToolUse", serde_json::json!({ "tool_name": "Bash" }));
        assert_eq!(signal_detail(&bash, Some("Bash")), None);
        let start = hook_event("SessionStart", serde_json::json!({ "model": "claude-x" }));
        assert_eq!(signal_detail(&start, None), None);
    }
}
