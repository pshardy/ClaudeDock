// Versioned envelope for Claude Code hook events.
//
// This is the contract between the bundled `claude-dock-hook.exe` helper
// (the producer, see src/bin/claude-dock-hook.rs) and the tray's IPC server
// (the consumer). The helper is intentionally NOT linked against this lib —
// pulling in Tauri/tokio would bloat a tiny stdin-to-pipe shim — so it builds
// the same JSON shape by hand. Keep the two in sync; `SCHEMA_VERSION` is the
// tripwire if they ever drift.
//
// Drift policy (per the plan): tolerate unknown fields rather than reject, and
// treat missing fields as "unknown", never as an error. serde's default
// behavior already ignores unknown fields, and every non-core field is
// Optional, so a newer Claude Code payload shape degrades gracefully.

use serde::{Deserialize, Serialize};

/// Bump only on a breaking change to the envelope below. The consumer logs the
/// version of every event so a mismatch is visible in debug.log immediately.
pub const SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookEvent {
    /// Envelope version (see `SCHEMA_VERSION`). Present on every event.
    pub schema_version: u32,
    /// Producer wall-clock timestamp, epoch milliseconds.
    pub ts: i64,
    /// Hook name: "Notification" | "Stop" | "SessionStart" | "SessionEnd",
    /// or an unrecognized future hook name passed through verbatim.
    pub event: String,
    /// Claude Code session UUID (joins to sessions/*.json `sessionId`).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Path to the session's JSONL transcript, when the hook payload carries it.
    #[serde(default)]
    pub transcript_path: Option<String>,
    /// Working directory of the session, when present.
    #[serde(default)]
    pub cwd: Option<String>,
    /// The raw hook stdin payload, preserved untouched for later inspection
    /// (e.g. notification message text). `Null` if stdin was empty/unparseable.
    #[serde(default)]
    pub payload: serde_json::Value,
    /// v2: the helper is blocked waiting for us to answer this event, and will
    /// print our verdict as the hook's stdout. Only ever set for a
    /// `PermissionRequest` on `ExitPlanMode`. Absent (false) on every replayed
    /// or logged event — a reply is meaningless once the helper has exited.
    #[serde(default)]
    pub expects_reply: bool,
    /// v2: correlates `Ack` / `Verdict` back to this request. Present whenever
    /// `expects_reply` is set.
    #[serde(default)]
    pub request_id: Option<String>,
}

/// What the tray writes back to a blocked helper, newline-delimited JSON on the
/// same pipe connection. Two lines per request: an `ack` as soon as we have the
/// plan on screen, then a `verdict` when the user answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Reply {
    /// "We have it, keep waiting." Without this the helper gives up after 1.5s
    /// and hands the decision back to the terminal prompt.
    Ack { request_id: String },
    /// The answer. `behavior` is what the helper turns into hook stdout.
    Verdict {
        request_id: String,
        #[serde(flatten)]
        verdict: Verdict,
    },
}

/// The user's answer to a plan. Mirrors what Claude Code 2.1.246 accepts under
/// `hookSpecificOutput.decision` — see `PLAN_DECISION_CONTRACT` in
/// src/bin/claude-dock-hook.rs for the exact stdout shape and where it came from.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "behavior", rename_all = "snake_case")]
pub enum Verdict {
    /// Approve. `updated_permissions` rides along as `decision.updatedPermissions`,
    /// which is how the terminal's "yes, and use auto mode" answer is expressed.
    Allow {
        #[serde(default)]
        updated_permissions: Vec<serde_json::Value>,
    },
    /// Reject, with the note the model will see as the denial reason.
    Deny {
        #[serde(default)]
        message: Option<String>,
    },
    /// "Not answering — show the normal prompt." The helper prints nothing,
    /// which is exactly what Claude Code treats as "this hook had no opinion".
    Passthrough,
}
