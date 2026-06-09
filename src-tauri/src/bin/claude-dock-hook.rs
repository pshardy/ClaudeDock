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

use std::io::{Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

// Must match ipc::event_schema::SCHEMA_VERSION.
const SCHEMA_VERSION: u32 = 1;
const PIPE_NAME: &str = r"\\.\pipe\claude-dock";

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
fn append_to_fallback(line: &str) -> std::io::Result<()> {
    let path = claude_dir()?.join("claude-dock-events.jsonl");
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

fn claude_dir() -> std::io::Result<std::path::PathBuf> {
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
    fn pct_coloring_starts_at_the_attention_thresholds() {
        assert!(!colored_pct(69.9).contains('\x1b'), "calm below 70");
        assert!(colored_pct(70.0).contains("\x1b[33m"), "yellow from 70");
        assert!(colored_pct(90.0).contains("\x1b[31m"), "red from 90");
    }
}
