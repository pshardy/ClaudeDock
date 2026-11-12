// claude-dock-hook.exe — the bundled hook helper Claude Code invokes.
//
// Claude Code runs this on the hooks in hooks::HOOK_EVENTS (Notification, Stop,
// SessionStart, SessionEnd, UserPromptSubmit, PreToolUse, PostToolUse), passing
// the hook payload on stdin and the hook name as argv[1]. This shim is
// event-agnostic — it forwards whatever argv[1] it's given — so the set can grow
// without touching it. We wrap the
// payload in the versioned envelope (see ipc::event_schema — kept in sync by
// hand, since linking the Tauri lib into this shim would bloat it from KBs to
// MBs) and deliver it to the tray:
//
//   1. preferred: write one line to the named pipe `\\.\pipe\claude-dock`.
//   2. fallback:  append the line to ~/.claude/claude-dock-events.jsonl, which
//                 the tray replays on its next startup.
//
// The same exe also serves as the Claude Code *status line* command
// (`claude-dock-hook.exe Status`): Claude pipes the statusline JSON — which
// carries the official subscription rate-limit percentages — and displays
// whatever we print. Status reports take a different delivery path (see
// `deliver_status`): pipe when the tray is up, a one-line overwrite snapshot
// for startup seeding, and never the replay log (a quota reading is current
// state, not a lifecycle event worth replaying).
//
// Hooks block Claude Code, so this must be fast and must never hang: every
// failure path falls through to the file, and we exit 0 regardless so a hiccup
// here never disrupts the user's session.
//
// One event is deliberately NOT fire-and-forget. A `PermissionRequest` for
// `ExitPlanMode` is Claude Code asking "approve this plan?", and we want the
// user to answer that in the dock's plan window instead of the terminal. For
// that one event we write the request, wait for the tray to answer, and print
// the answer as the hook's stdout — see `serve_plan_decision`. Every way that
// can go wrong ends in empty stdout, which Claude Code reads as "this hook had
// no opinion", so it falls back to its own prompt. The user is never stranded.

use std::io::{BufRead, Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

// Must match ipc::event_schema::SCHEMA_VERSION.
const SCHEMA_VERSION: u32 = 2;

/// How long we wait for the tray to say "I have this plan on screen". The tray
/// answers as soon as it registers the plan, so this only has to cover process
/// wake-up. No ack means no dock, or a wedged one: hand back to the terminal.
const ACK_TIMEOUT_MS: u64 = 1500;

/// The dock's named pipe. A debug helper talks to a debug dock only. Keep in
/// step with `ipc::named_pipe::PIPE_NAME`.
#[cfg(not(debug_assertions))]
const PIPE_NAME: &str = r"\\.\pipe\claude-dock";
#[cfg(debug_assertions)]
const PIPE_NAME: &str = r"\\.\pipe\claude-dock-dev";

/// The fallback log, inside Claude Code's config directory, for events the
/// pipe could not take. A debug helper writes its own file, so the release
/// dock never replays debug events. Keep in step with `devbuild::EVENTS_FILE`.
#[cfg(not(debug_assertions))]
const EVENTS_FILE: &str = "claude-dock-events.jsonl";
#[cfg(debug_assertions)]
const EVENTS_FILE: &str = "claude-dock-dev-events.jsonl";

fn main() {
    // argv[1] is the hook name passed by the installed hook command.
    let arg_event = std::env::args().nth(1);

    // Read the whole hook payload from stdin (may be empty for some hooks).
    // This blocks until Claude Code closes stdin; Claude Code's own per-hook
    // timeout is the external backstop against a pathological producer.
    let mut stdin_buf = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin_buf);
    let payload: serde_json::Value =
        serde_json::from_str(stdin_buf.trim()).unwrap_or(serde_json::Value::Null);

    let str_field = |key: &str| -> Option<String> {
        payload
            .get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    };

    // Prefer the explicit argv name; fall back to the payload's own field.
    let event = arg_event
        .filter(|s| !s.is_empty())
        .or_else(|| str_field("hook_event_name"))
        .unwrap_or_else(|| "Unknown".to_string());

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let envelope = serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "ts": ts,
        "event": event,
        "session_id": str_field("session_id"),
        "transcript_path": str_field("transcript_path"),
        "cwd": str_field("cwd"),
        "payload": payload,
    });

    // The one blocking event: a plan waiting on the user's approval. Anything
    // we decline here (a subagent's plan, a payload with no plan text) falls
    // through to the ordinary fire-and-forget path below.
    if event == "PermissionRequest" && is_user_plan_approval(&payload) {
        serve_plan_decision(envelope);
        return;
    }

    let line = envelope.to_string();
    if event == "Status" {
        deliver_status(&line, &payload);
        // Whatever we print is the status line Claude Code displays.
        let text = format_status_line(&payload);
        if !text.is_empty() {
            println!("{text}");
        }
        return;
    }
    deliver(&line);
}

/// The stdout contract for a `PermissionRequest` hook, as accepted by Claude
/// Code 2.1.246:
///
/// ```json
/// { "hookSpecificOutput": {
///     "hookEventName": "PermissionRequest",
///     "decision": { "behavior": "allow",
///                   "updatedInput": { "plan": "..." },
///                   "updatedPermissions": [] } } }
/// ```
///
/// `behavior` is nested inside `decision`; it is not a flat string, and there is
/// no `escalate` value — printing nothing is how a hook declines to decide. The
/// published docs describe a different, flat shape that this version does not
/// parse, so this was read out of the binary instead. If plan approval stops
/// working after a Claude Code upgrade, re-check this function first.
///
/// **`updatedInput` is required on allow, and it is not optional decoration.**
/// `ExitPlanMode` declares `requiresUserInteraction()`, and Claude Code's
/// permission path reads:
///
/// ```js
/// if (!hvo(tool, hookUpdatedInput) && tool.requiresUserInteraction?.()) return ask
/// hvo = (tool, updatedInput) => updatedInput !== undefined && !tg(tool)
/// ```
///
/// A hook that allows without `updatedInput` fails that guard, gets `ask` back,
/// and the caller converts `ask` into `deny`. The plan is refused and the model
/// re-asks. Supplying `updatedInput` satisfies `hvo`, the guard is skipped, the
/// permission check returns `null` ("no objection"), and the allow stands.
///
/// We echo the tool's ORIGINAL input verbatim. `updatedInput` becomes the input
/// the tool actually runs with (`let l = a.updatedInput ?? t`), so echoing is the
/// only value that cannot change what the user approved.
fn decision_stdout(
    verdict: &serde_json::Value,
    original_tool_input: &serde_json::Value,
) -> Option<String> {
    let behavior = verdict.get("behavior")?.as_str()?;
    let decision = match behavior {
        "allow" => {
            let perms = verdict
                .get("updated_permissions")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([]));
            serde_json::json!({
                "behavior": "allow",
                "updatedInput": original_tool_input.clone(),
                "updatedPermissions": perms,
            })
        }
        "deny" => {
            let msg = verdict
                .get("message")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Rejected in Claude Dock.");
            serde_json::json!({ "behavior": "deny", "message": msg, "interrupt": false })
        }
        // "passthrough", and anything we don't recognize: say nothing.
        _ => return None,
    };
    Some(
        serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "PermissionRequest",
                "decision": decision,
            }
        })
        .to_string(),
    )
}

/// Is this the user's own plan awaiting approval? A subagent's plan is not the
/// user's to approve, and a payload without plan text would give the window
/// nothing to show. Both fall through to Claude Code's own prompt.
fn is_user_plan_approval(payload: &serde_json::Value) -> bool {
    payload.get("tool_name").and_then(|v| v.as_str()) == Some("ExitPlanMode")
        && payload.get("agent_id").and_then(|v| v.as_str()).is_none()
        && payload
            .pointer("/tool_input/plan")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
}

/// Ask the tray to get a decision from the user, and print whatever it says.
///
/// Silence is the safe answer everywhere: no dock, no ack, a broken pipe, a
/// timeout, or a `passthrough` verdict all print nothing, and Claude Code falls
/// back to its own approval prompt.
fn serve_plan_decision(mut envelope: serde_json::Value) {
    use std::sync::mpsc;
    use std::time::Duration;

    // Kept aside before the envelope is moved into the worker: an `allow` has to
    // echo this back as `updatedInput` (see `decision_stdout`).
    let tool_input = envelope
        .pointer("/payload/tool_input")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));

    let request_id = mint_request_id();
    if let Some(obj) = envelope.as_object_mut() {
        obj.insert("expects_reply".into(), serde_json::Value::Bool(true));
        obj.insert("request_id".into(), request_id.clone().into());
    }
    let line = envelope.to_string();

    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let want = request_id.clone();
    // Detached on purpose: if we give up waiting, process exit reaps it.
    let _worker = std::thread::spawn(move || {
        let Ok(mut pipe) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(PIPE_NAME)
        else {
            return;
        };
        if pipe.write_all(line.as_bytes()).is_err()
            || pipe.write_all(b"\n").is_err()
            || pipe.flush().is_err()
        {
            return;
        }
        let reader = std::io::BufReader::new(pipe);
        for reply in reader.lines() {
            let Ok(reply) = reply else { return };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(reply.trim()) else {
                continue;
            };
            if v.get("request_id").and_then(|x| x.as_str()) != Some(want.as_str()) {
                continue;
            }
            let done = v.get("type").and_then(|x| x.as_str()) == Some("verdict");
            if tx.send(v).is_err() || done {
                return;
            }
        }
    });

    // Stage 1: the tray has the plan on screen.
    match rx.recv_timeout(Duration::from_millis(ACK_TIMEOUT_MS)) {
        Ok(v) if v.get("type").and_then(|x| x.as_str()) == Some("ack") => {}
        // A verdict this fast is unusual but perfectly valid — take it. The dock
        // answers this way when the session is out of the configured review
        // scope, so the terminal prompt appears with no added delay.
        Ok(v) => {
            print_verdict(&v, &tool_input);
            return;
        }
        Err(_) => return,
    }

    // Stage 2: the user decides. There is no deadline, because the plan waits
    // until the user answers it. If the tray exits or the pipe breaks, the worker
    // returns and drops `tx`, so `recv` fails at once and we print nothing.
    // Claude Code's hook timeout (`hooks::timeout_for`) covers a tray that is
    // still running but never answers.
    if let Ok(v) = rx.recv() {
        print_verdict(&v, &tool_input);
    }
}

fn print_verdict(reply: &serde_json::Value, tool_input: &serde_json::Value) {
    if let Some(out) = decision_stdout(reply, tool_input) {
        println!("{out}");
    }
}

/// Unique enough to pair one request with its reply on one connection. The pipe
/// carries a single exchange per process, so pid plus a clock reading is plenty.
fn mint_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

/// Deliver one line, bounding total time so a stalled pipe server can never
/// wedge the hook (Claude Code blocks while a hook runs). The pipe write happens
/// on a detached worker; if it hasn't finished by the deadline — or failed
/// outright — we append to the fallback buffer instead. On a timeout the
/// abandoned worker is reaped by process exit before its write can complete, so
/// the same event is not delivered twice.
fn deliver(line: &str) {
    if !try_pipe_bounded(line) {
        let _ = append_to_fallback(line);
    }
}

/// Deliver one Status (account usage) report. Same bounded pipe attempt, but the
/// fallback is different: instead of appending to the replay log — hundreds of
/// near-identical quota ticks per day would bloat it for zero replay value — we
/// overwrite a one-line snapshot the tray reads once at startup. Written even
/// when the pipe succeeded, so the snapshot is always the newest report a
/// restarted tray can seed from. Skipped entirely when the payload carries no
/// `rate_limits` (API-key sessions): nothing useful to snapshot.
fn deliver_status(line: &str, payload: &serde_json::Value) {
    let _ = try_pipe_bounded(line);
    if payload.get("rate_limits").is_some() {
        let _ = write_usage_snapshot(line);
    }
}

/// Attempt the pipe write on a detached worker, bounded to 1.5s. True iff the
/// write completed in time. On timeout the abandoned worker is reaped by process
/// exit before its write can complete, so an event is never delivered twice.
fn try_pipe_bounded(line: &str) -> bool {
    use std::sync::mpsc;
    use std::time::Duration;

    let (tx, rx) = mpsc::channel();
    let payload = line.to_string();
    let _worker = std::thread::spawn(move || {
        let _ = tx.send(write_to_pipe(&payload));
    });
    matches!(rx.recv_timeout(Duration::from_millis(1500)), Ok(Ok(())))
}

/// Connect to the tray's named pipe as a client and write one line.
/// On Windows a named pipe can be opened as an ordinary file for writing.
fn write_to_pipe(line: &str) -> std::io::Result<()> {
    let mut pipe = std::fs::OpenOptions::new().write(true).open(PIPE_NAME)?;
    pipe.write_all(line.as_bytes())?;
    pipe.write_all(b"\n")?;
    pipe.flush()
}

/// Append the line to ~/.claude/claude-dock-events.jsonl (newline-terminated).
/// A debug build appends to claude-dock-dev-events.jsonl instead.
fn append_to_fallback(line: &str) -> std::io::Result<()> {
    let path = claude_dir()?.join(EVENTS_FILE);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(line.as_bytes())?;
    file.write_all(b"\n")
}

/// Overwrite ~/.claude/claude-dock-usage.json with this report (one envelope
/// line). Temp-then-rename so the tray can never read a torn line; the temp name
/// is per-PID so two sessions reporting at once don't trample each other's
/// in-flight write (last rename wins — both are valid reports).
fn write_usage_snapshot(line: &str) -> std::io::Result<()> {
    let dir = claude_dir()?;
    let _ = std::fs::create_dir_all(&dir);
    let tmp = dir.join(format!("claude-dock-usage.{}.tmp", std::process::id()));
    std::fs::write(&tmp, format!("{line}\n"))?;
    std::fs::rename(&tmp, dir.join("claude-dock-usage.json"))
}

/// Claude Code's config dir: `CLAUDE_CONFIG_DIR` when it is set to a non-empty
/// value, else `%USERPROFILE%\.claude`. The helper is spawned by `claude` itself,
/// so it inherits that session's environment and always agrees with it.
fn claude_dir() -> std::io::Result<std::path::PathBuf> {
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return Ok(std::path::PathBuf::from(trimmed));
        }
    }
    let home = std::env::var("USERPROFILE").map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "USERPROFILE not set")
    })?;
    Ok(std::path::Path::new(&home).join(".claude"))
}

/// Render the status line Claude Code displays: model, context %, and the
/// subscription 5-hour / weekly usage — whichever of those the payload carries
/// (rate limits only exist for subscription auth, and only after the first API
/// response). Empty string when nothing is available (shows no status line).
fn format_status_line(payload: &serde_json::Value) -> String {
    const DIM: &str = "\x1b[2m";
    const RESET: &str = "\x1b[0m";

    let pct_at = |ptr: &str| payload.pointer(ptr).and_then(|v| v.as_f64());

    let mut parts: Vec<String> = Vec::new();
    if let Some(model) = payload
        .pointer("/model/display_name")
        .and_then(|v| v.as_str())
    {
        parts.push(model.to_string());
    }
    if let Some(pct) = pct_at("/context_window/used_percentage") {
        parts.push(format!("{DIM}ctx{RESET} {}", colored_pct(pct)));
    }
    if let Some(pct) = pct_at("/rate_limits/five_hour/used_percentage") {
        parts.push(format!("{DIM}5h{RESET} {}", colored_pct(pct)));
    }
    if let Some(pct) = pct_at("/rate_limits/seven_day/used_percentage") {
        parts.push(format!("{DIM}wk{RESET} {}", colored_pct(pct)));
    }
    parts.join(&format!(" {DIM}·{RESET} "))
}

/// "62%", plain below 70, yellow from 70, red from 90 — quiet until it matters.
fn colored_pct(pct: f64) -> String {
    let body = format!("{}%", pct.round() as i64);
    if pct >= 90.0 {
        format!("\x1b[31m{body}\x1b[0m")
    } else if pct >= 70.0 {
        format!("\x1b[33m{body}\x1b[0m")
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_line_renders_all_available_segments() {
        let line = format_status_line(&serde_json::json!({
            "model": { "display_name": "Fable 5" },
            "context_window": { "used_percentage": 12.4 },
            "rate_limits": {
                "five_hour": { "used_percentage": 62.0, "resets_at": 1 },
                "seven_day": { "used_percentage": 23.5, "resets_at": 2 }
            }
        }));
        for needle in ["Fable 5", "ctx", "12%", "5h", "62%", "wk", "24%"] {
            assert!(line.contains(needle), "missing {needle:?} in {line:?}");
        }
    }

    #[test]
    fn status_line_omits_missing_segments() {
        // API-key session: no rate_limits → just model + context.
        let line = format_status_line(&serde_json::json!({
            "model": { "display_name": "Fable 5" },
            "context_window": { "used_percentage": 3 }
        }));
        assert!(line.contains("Fable 5"));
        assert!(line.contains("ctx"));
        assert!(!line.contains("5h"));
        assert!(!line.contains("wk"));
        // Nothing at all → empty (Claude Code shows no status line).
        assert_eq!(format_status_line(&serde_json::Value::Null), "");
    }

    #[test]
    fn plan_decisions_serialize_to_the_shape_claude_code_parses() {
        let input = serde_json::json!({"plan": "# Do the thing"});
        let allow = decision_stdout(&serde_json::json!({"behavior": "allow"}), &input).unwrap();
        let v: serde_json::Value = serde_json::from_str(&allow).unwrap();
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
        assert_eq!(v["hookSpecificOutput"]["decision"]["behavior"], "allow");

        let deny = decision_stdout(
            &serde_json::json!({"behavior": "deny", "message": "needs a rollback step"}),
            &input,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&deny).unwrap();
        assert_eq!(v["hookSpecificOutput"]["decision"]["behavior"], "deny");
        assert_eq!(
            v["hookSpecificOutput"]["decision"]["message"],
            "needs a rollback step"
        );
    }

    /// Without `updatedInput`, Claude Code turns our allow into a deny and the
    /// model re-asks — `ExitPlanMode` declares `requiresUserInteraction()`. This
    /// is the whole reason Accept works, so assert it directly.
    #[test]
    fn allow_echoes_the_original_tool_input() {
        let input = serde_json::json!({"plan": "# Rename the thing\n\nbody"});
        let out = decision_stdout(&serde_json::json!({"behavior": "allow"}), &input).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["hookSpecificOutput"]["decision"]["updatedInput"], input);
        // Accept's switch to auto mode rides in `updatedPermissions`; it must
        // reach Claude Code unchanged.
        let set_mode = serde_json::json!({"type": "setMode", "mode": "auto", "destination": "session"});
        let out = decision_stdout(
            &serde_json::json!({"behavior": "allow", "updated_permissions": [set_mode.clone()]}),
            &input,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v["hookSpecificOutput"]["decision"]["updatedPermissions"],
            serde_json::json!([set_mode])
        );
        // Deny must NOT carry it — the tool never runs.
        let out = decision_stdout(&serde_json::json!({"behavior": "deny"}), &input).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v["hookSpecificOutput"]["decision"]["updatedInput"].is_null());
    }

    #[test]
    fn passthrough_and_junk_print_nothing() {
        // Empty stdout is what Claude Code reads as "no opinion" — the only safe
        // default, and the one every failure path lands on.
        let i = serde_json::json!({});
        assert!(decision_stdout(&serde_json::json!({"behavior": "passthrough"}), &i).is_none());
        assert!(decision_stdout(&serde_json::json!({"behavior": "nonsense"}), &i).is_none());
        assert!(decision_stdout(&serde_json::json!({}), &i).is_none());
    }

    #[test]
    fn only_the_users_own_plan_blocks() {
        let plan = |extra: serde_json::Value| {
            let mut v = serde_json::json!({
                "tool_name": "ExitPlanMode",
                "tool_input": {"plan": "# Do the thing"}
            });
            for (k, val) in extra.as_object().unwrap() {
                v[k] = val.clone();
            }
            v
        };
        assert!(is_user_plan_approval(&plan(serde_json::json!({}))));
        // A subagent's plan is not the user's to approve.
        assert!(!is_user_plan_approval(&plan(
            serde_json::json!({"agent_id": "a1"})
        )));
        // Nothing to render.
        assert!(!is_user_plan_approval(&serde_json::json!({
            "tool_name": "ExitPlanMode", "tool_input": {"plan": "   "}
        })));
        assert!(!is_user_plan_approval(&serde_json::json!({
            "tool_name": "Bash", "tool_input": {"plan": "x"}
        })));
    }

    #[test]
    fn pct_coloring_starts_at_the_attention_thresholds() {
        assert!(!colored_pct(69.9).contains('\x1b'), "calm below 70");
        assert!(colored_pct(70.0).contains("\x1b[33m"), "yellow from 70");
        assert!(colored_pct(90.0).contains("\x1b[31m"), "red from 90");
    }
}
