// Phase 1a detection layer: poll the sessions dir, confirm liveness, derive a
// canonical per-session snapshot, and log every transition. No UI — the gate
// for this phase is watching transitions appear in debug.log in real time.
//
// A plain OS thread (not async) drives the 2.5s loop: liveness is a sync Win32
// call and the work per cycle is trivial, so tokio buys nothing here yet. The
// named-pipe hook server in Phase 1b will introduce the async runtime.

mod actor;
mod jsonl_infer;
pub mod pid_liveness;
pub mod sessions_poll;

pub use actor::{HookSignal, SessionStatus, WatcherMsg, WatcherTx};

use crate::logging;
use sessions_poll::RawSessionFile;
use std::time::Duration;
use tauri::{AppHandle, Manager, Runtime};

const POLL_INTERVAL: Duration = Duration::from_millis(2500);

/// Activity inferred from the session file's `status` field. `Unknown` is the
/// honest answer for IDE-hosted sessions that don't write `status`; the poll
/// loop then falls back to transcript-JSONL inference (`jsonl_infer`) to recover
/// Busy/Idle for them, and only sessions with no transcript signal stay Unknown.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Activity {
    Busy,
    Idle,
    /// Blocked on the user (a Notification hook fired). This is the signal the
    /// notification dispatcher (Phase 2) keys off — and the only activity that
    /// IDE-hosted sessions, which never write `status`, can reach.
    Waiting,
    Unknown,
}

/// Tool calls that block waiting for the user, so a session sitting on one is
/// `Waiting` (it should prompt you), not `Busy`: `AskUserQuestion` is a question
/// with options, `ExitPlanMode` presents a plan for approval. Shared by the
/// `PreToolUse` hook mapping (`Activity::from_hook`) and the transcript
/// inferencer (`jsonl_infer`) so the push and pull channels agree. Other tools
/// (Bash, Edit, …) run unattended, and a permission gate on them is not
/// distinguishable from normal execution, so they stay `Busy`.
pub(crate) const BLOCKING_TOOLS: &[&str] = &["AskUserQuestion", "ExitPlanMode"];

impl Activity {
    fn from_status(status: &Option<String>) -> Activity {
        match status.as_deref() {
            Some("busy") => Activity::Busy,
            Some("idle") => Activity::Idle,
            _ => Activity::Unknown,
        }
    }

    /// The activity a hook event asserts, if any.
    /// - `Notification` → blocked on the user (`Waiting`). The VS Code extension
    ///   owns its prompt UX and suppresses *this* hook, so VS Code sessions never
    ///   see it — but they DO fire the lifecycle/activity hooks below.
    /// - `UserPromptSubmit` / `PostToolUse` → a turn is in progress (`Busy`).
    /// - `PreToolUse` → `Busy`, unless the tool blocks for the user (a question:
    ///   `BLOCKING_TOOLS`), which is `Waiting` — surfacing it the instant it's
    ///   asked rather than waiting for the transcript poll to notice.
    /// - `Stop` → the turn finished (`Idle`).
    /// `SessionStart` is discovery-only and `SessionEnd` is handled as a removal
    /// by the actor, not here; both (and any unknown event) assert nothing.
    fn from_hook(event: &str, tool_name: Option<&str>) -> Option<Activity> {
        match event {
            "Notification" => Some(Activity::Waiting),
            "Stop" => Some(Activity::Idle),
            "UserPromptSubmit" | "PostToolUse" => Some(Activity::Busy),
            "PreToolUse" => Some(match tool_name {
                Some(t) if BLOCKING_TOOLS.contains(&t) => Activity::Waiting,
                _ => Activity::Busy,
            }),
            _ => None,
        }
    }
}

/// Canonical view of one running session, emitted to the frontend and logged.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionSnapshot {
    pub pid: u32,
    pub session_id: String,
    pub cwd: String,
    pub host: String,
    pub name: Option<String>,
    pub activity: Activity,
    pub status_raw: Option<String>,
    pub updated_at: Option<i64>,
    pub version: Option<String>,
    pub kind: Option<String>,
    pub started_at: Option<i64>,
    /// The IDE window hosting this session (Phase 1d), resolved once at
    /// discovery and cached. `None` for CLI/Desktop/SDK sessions or when no
    /// window could be resolved.
    pub ide: Option<crate::win::IdeWindow>,
    /// User muted notifications for this session (Phase 4). Actor-owned: the poll
    /// layer always emits `false` and the actor re-stamps the real value onto each
    /// refreshed snapshot, exactly like the cached `ide` window above. In-memory
    /// only — mute lasts the session's lifetime, not across app restarts.
    pub muted: bool,
    /// What the session is working on: the last submitted prompt, reduced to one
    /// bounded line. Hook-fed and actor-owned (re-stamped across poll refreshes).
    /// With several sessions in one folder this line is what tells them apart.
    pub current_task: Option<String>,
    /// What it's blocked on while `Waiting`: the Notification hook's message or a
    /// pending question's text. Cleared as soon as work resumes or the turn ends,
    /// so it can never describe yesterday's prompt.
    pub waiting_message: Option<String>,
    /// First line of the last assistant message (the Stop hook payload) — what
    /// the session just finished saying.
    pub last_reply: Option<String>,
    /// When `activity` last changed, epoch ms — drives "waiting 14m". `None`
    /// until the first observed transition (we won't invent a duration).
    pub activity_since: Option<i64>,
    /// Model + context-window fill, relayed from this session's status line.
    /// Only updates while the session is mid-turn; `status_ts` says how fresh.
    pub model: Option<String>,
    pub context_pct: Option<f64>,
    pub status_ts: Option<i64>,
    /// Subagents active right now (agent_ids seen recently in tool hooks).
    pub agents: u32,
    /// Tombstone marker: set only on "recently ended" entries the actor retains
    /// for a few minutes after the process disappears. `None` on live sessions.
    pub ended_at: Option<i64>,
    /// SessionEnd hook `reason` (clear / logout / prompt_input_exit / other),
    /// when one arrived before the process vanished.
    pub end_reason: Option<String>,
}

/// One subscription rate-limit window, as Claude Code's status line reports it
/// (`rate_limits.five_hour` / `rate_limits.seven_day` on the statusline stdin).
/// `used_percentage` is server-computed against the plan's (opaque) limit units —
/// the same numbers `/usage` shows, not a local token estimate.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct RateWindow {
    /// 0–100.
    pub used_percentage: f64,
    /// Unix epoch *seconds* when this window resets, when reported.
    pub resets_at: Option<i64>,
}

/// Account-level plan usage, last reported by any session's status line. Unlike
/// `SessionSnapshot` this is global (the subscription quota is shared across
/// sessions), so the actor keeps exactly one — newest report wins.
#[derive(Debug, Clone, serde::Serialize)]
pub struct UsageState {
    pub five_hour: Option<RateWindow>,
    pub seven_day: Option<RateWindow>,
    /// Producer wall-clock of the report, epoch ms (the envelope `ts`).
    pub ts: i64,
    /// Session that reported it. Diagnostic only — the values are account-wide.
    pub session_id: Option<String>,
}

impl UsageState {
    /// True when the quota readings (not the timestamp) match. The actor's emit
    /// gate: status ticks arrive every assistant message but the percentages
    /// move slowly, so unchanged readings shouldn't wake the frontend.
    pub fn same_readings(&self, other: &UsageState) -> bool {
        self.five_hour == other.five_hour && self.seven_day == other.seven_day
    }
}

fn host_from_entrypoint(entrypoint: &Option<String>) -> String {
    match entrypoint.as_deref() {
        Some("claude-vscode") => "VS Code".to_string(),
        Some("cli") => "CLI".to_string(),
        Some("claude-desktop") => "Desktop".to_string(),
        Some("sdk-ts") => "SDK".to_string(),
        // Keep unknown entrypoints verbatim (e.g. a future "claude-rider").
        Some(other) => other.to_string(),
        None => "unknown".to_string(),
    }
}

fn to_snapshot(raw: RawSessionFile) -> SessionSnapshot {
    let activity = Activity::from_status(&raw.status);
    let host = host_from_entrypoint(&raw.entrypoint);
    SessionSnapshot {
        pid: raw.pid,
        host,
        activity,
        name: raw.name,
        status_raw: raw.status,
        updated_at: raw.updated_at,
        version: raw.version,
        kind: raw.kind,
        started_at: raw.started_at,
        session_id: raw.session_id,
        cwd: raw.cwd,
        // Resolved by the actor at discovery (needs the PID + Win32); the poll
        // layer only knows the session file.
        ide: None,
        // Everything below is actor-owned (hook/status-fed); the poll layer
        // never sets it and the actor re-stamps the real values across refreshes.
        muted: false,
        current_task: None,
        waiting_message: None,
        last_reply: None,
        activity_since: None,
        model: None,
        context_pct: None,
        status_ts: None,
        agents: 0,
        ended_at: None,
        end_reason: None,
    }
}

/// First non-empty line of `text`, trimmed and capped at `max_chars` (with an
/// ellipsis when cut). Snapshots carry these bounded previews — never the full
/// prompt/reply — so the emit payload stays small and the panel stays one-line.
/// `None` for whitespace-only input.
pub(crate) fn summarize(text: &str, max_chars: usize) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut out: String = line.chars().take(max_chars).collect();
    if line.chars().count() > max_chars {
        out.push('…');
    }
    Some(out)
}

/// Last two path segments of a cwd, for compact logs (`worktrees/project`).
pub(crate) fn short_cwd(cwd: &str) -> String {
    let normalized = cwd.replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    match parts.as_slice() {
        [] => cwd.to_string(),
        [only] => only.to_string(),
        [.., parent, last] => format!("{parent}/{last}"),
    }
}

/// Start the watcher. Spawns the actor (canonical-map owner) and the poll thread
/// that feeds it, and returns a sender the hook IPC layer uses to push events
/// into the same actor. The registries are the shared read-only mirrors the
/// actor refreshes on each emit, for commands to resolve state from. Returns
/// immediately.
pub fn start<R: Runtime>(
    app: AppHandle<R>,
    registry: crate::state::SessionRegistry,
    usage_registry: crate::state::UsageRegistry,
) -> WatcherTx {
    let (tx, rx) = std::sync::mpsc::channel::<WatcherMsg>();

    // Actor: the single owner of the canonical session map. All transition
    // logging + frontend emits happen here, fed by both producers below.
    {
        let app = app.clone();
        std::thread::spawn(move || actor::run(app, rx, registry, usage_registry));
    }

    // Poll thread: scan + liveness every cycle, then hand the alive set to the
    // actor. A plain OS thread (not async): liveness is a sync Win32 call and
    // per-cycle work is trivial, so tokio buys nothing here.
    let poll_tx = tx.clone();
    std::thread::spawn(move || {
        let claude_dir = match app.path().home_dir() {
            Ok(home) => home.join(".claude"),
            Err(e) => {
                logging::log(&format!("FATAL: cannot resolve home dir: {e}"));
                return;
            }
        };
        let sessions_dir = claude_dir.join("sessions");
        // Tertiary channel: recovers Busy/Idle for sessions that don't write
        // `status` (VS Code / Desktop / SDK) by tailing their transcript.
        let mut inferencer = jsonl_infer::Inferencer::new(claude_dir.join("projects"));
        logging::log(&format!("watching: {}", sessions_dir.display()));

        loop {
            let (records, parse_errors) = sessions_poll::scan(&sessions_dir);
            if parse_errors > 0 {
                logging::log(&format!(
                    "(skipped {parse_errors} unparseable session file(s) this cycle)"
                ));
            }

            // Keep only sessions whose process is actually alive.
            let mut alive: Vec<SessionSnapshot> = Vec::new();
            for record in records {
                if !pid_liveness::is_alive(record.pid) {
                    continue;
                }
                let mut snap = to_snapshot(record);
                // No `status` in the file (IDE-hosted etc.) → try transcript
                // inference. This rides the poll activity+timestamp slot, so the
                // actor fuses it exactly like a CLI session's `status`.
                if snap.status_raw.is_none() {
                    if let Some((activity, ts)) =
                        inferencer.infer(&snap.session_id, &snap.cwd)
                    {
                        snap.activity = activity;
                        snap.updated_at = Some(ts);
                    }
                }
                alive.push(snap);
            }

            // Bound the inference caches to the live set so they don't grow
            // across a long-running session.
            let live_ids: std::collections::HashSet<String> =
                alive.iter().map(|s| s.session_id.clone()).collect();
            inferencer.retain_alive(&live_ids);

            if poll_tx.send(WatcherMsg::Poll(alive)).is_err() {
                break; // actor gone → app shutting down
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    });

    tx
}

#[cfg(test)]
mod tests {
    use super::summarize;

    #[test]
    fn summarize_takes_first_nonempty_line_and_caps_length() {
        assert_eq!(summarize("  \n\nfix the bug\nthen more", 160).as_deref(), Some("fix the bug"));
        // Char-safe truncation with an ellipsis marker.
        assert_eq!(summarize("abcdef", 4).as_deref(), Some("abcd…"));
        // Exactly at the cap: untouched.
        assert_eq!(summarize("abcd", 4).as_deref(), Some("abcd"));
        // Whitespace-only input carries no preview.
        assert_eq!(summarize("   \n\t\n", 160), None);
    }
}
