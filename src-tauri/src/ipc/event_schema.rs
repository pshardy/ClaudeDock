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
pub const SCHEMA_VERSION: u32 = 1;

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
}
