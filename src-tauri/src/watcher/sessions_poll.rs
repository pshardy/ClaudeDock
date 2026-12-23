// Scan + parse `~/.claude/sessions/*.json`.
//
// VERIFIED schema (2026-05-28, 13 live files across CC 2.1.145–2.1.154):
//   always:   pid, sessionId, cwd, kind, entrypoint
//   usually:  startedAt, version, peerProtocol
//   sometimes: status, waitingFor, updatedAt, name, bridgeSessionId
//
// `status` values seen up to CC 2.1.357:
//   "busy"     a turn is running
//   "idle"     the turn ended
//   "shell"    the turn ended and a background shell is still running
//   "waiting"  a prompt or dialog is open; `waitingFor` says which kind, for
//              example "input needed" for an AskUserQuestion
//
// `entrypoint:"cli"` sessions write `status` from v2.1.150 on. IDE-hosted
// sessions (claude-vscode, etc.) may omit it — hence everything
// past the core fields is Optional, and serde ignores unknown fields so we
// tolerate schema drift across CC releases.

use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
pub struct RawSessionFile {
    pub pid: u32,
    #[serde(rename = "sessionId")]
    pub session_id: String,
    pub cwd: String,
    #[serde(rename = "startedAt")]
    pub started_at: Option<i64>,
    pub version: Option<String>,
    pub kind: Option<String>,
    pub entrypoint: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "waitingFor")]
    pub waiting_for: Option<String>,
    #[serde(rename = "updatedAt")]
    pub updated_at: Option<i64>,
    pub name: Option<String>,
}

/// Parse every `*.json` in `sessions_dir`. Returns the parsed records plus a
/// count of files we could not parse (mid-write races or unmodeled schema) so
/// the caller can log noise without failing.
pub fn scan(sessions_dir: &Path) -> (Vec<RawSessionFile>, usize) {
    let mut parsed = Vec::new();
    let mut parse_errors = 0usize;

    let entries = match std::fs::read_dir(sessions_dir) {
        Ok(entries) => entries,
        Err(_) => return (parsed, parse_errors), // dir missing yet → no sessions
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(content) => match serde_json::from_str::<RawSessionFile>(&content) {
                Ok(record) => parsed.push(record),
                Err(_) => parse_errors += 1,
            },
            Err(_) => parse_errors += 1,
        }
    }

    (parsed, parse_errors)
}
