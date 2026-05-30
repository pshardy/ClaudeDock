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
    deliver(&line);
}

/// Deliver one line, bounding total time so a stalled pipe server can never
/// wedge the hook (Claude Code blocks while a hook runs). The pipe write happens
/// on a detached worker; if it hasn't finished by the deadline — or failed
/// outright — we append to the fallback buffer instead. On a timeout the
/// abandoned worker is reaped by process exit before its write can complete, so
/// the same event is not delivered twice.
fn deliver(line: &str) {
    use std::sync::mpsc;
    use std::time::Duration;

    let (tx, rx) = mpsc::channel();
    let payload = line.to_string();
    let _worker = std::thread::spawn(move || {
        let _ = tx.send(write_to_pipe(&payload));
    });

    match rx.recv_timeout(Duration::from_millis(1500)) {
        Ok(Ok(())) => {} // delivered over the pipe
        _ => {
            let _ = append_to_fallback(line);
        }
    }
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
    let home = std::env::var("USERPROFILE").map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "USERPROFILE not set")
    })?;
    let path = std::path::Path::new(&home)
        .join(".claude")
        .join("claude-dock-events.jsonl");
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
