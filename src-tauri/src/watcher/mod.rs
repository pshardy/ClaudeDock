// Phase 1a detection layer: poll the sessions dir, confirm liveness, derive a
// canonical per-session snapshot, and log every transition. No UI — the gate
// for this phase is watching transitions appear in debug.log in real time.
//
// A plain OS thread (not async) drives the 2.5s loop: liveness is a sync Win32
// call and the work per cycle is trivial, so tokio buys nothing here yet. The
// named-pipe hook server in Phase 1b will introduce the async runtime.

mod actor;
pub(crate) mod jsonl_infer;
pub mod pid_liveness;
pub mod sessions_poll;

pub use actor::{HookSignal, SessionStatus, WatcherMsg, WatcherTx};

use crate::logging;
use sessions_poll::RawSessionFile;
use std::time::Duration;
use tauri::{AppHandle, Manager, Runtime};

const POLL_INTERVAL: Duration = Duration::from_millis(2500);

/// Activity inferred from the session file's `status` field. `Unknown` is the
/// honest answer when the file has no `status` (some IDE-hosted sessions) or one
/// that doesn't settle the question. The poll loop then falls back to
/// transcript-JSONL inference (`jsonl_infer`), and only sessions with no
/// transcript signal stay Unknown.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Activity {
    Busy,
    Idle,
    /// Blocked on the user: a question, a plan to approve, or a permission
    /// prompt (a `Notification` hook). The panel reads it as "Needs you", and
    /// it is the only state that turns the tray lens amber.
    Waiting,
    /// The turn finished while you weren't looking, and you haven't looked at
    /// the session since. It needs nothing from you, so the panel reads it as a
    /// brighter "Idle". The actor's done-latch sets it (see `update_latch`), and
    /// it becomes `Idle` once you attend the session or `Busy` when new work
    /// starts. Entering it raises a "finished" toast, unless Settings asks for
    /// toasts only when a session needs you.
    Unseen,
    /// The turn ended (would otherwise be `Idle`) but a background task the agent
    /// launched is still running — Claude will be re-invoked when it finishes, so
    /// this is "still working, but you can type", NOT "done, your move". Never
    /// raises a toast (it isn't `Waiting`); a *real* attention request raised while
    /// background work runs still surfaces as `Waiting` and notifies. Derived from
    /// the transcript (outstanding `backgroundTaskId` launches vs. terminal
    /// `<task-notification>`s), not from any `status` field or hook event directly.
    Background,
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
    /// The name that the panel and docks on other PCs get, as in serde's form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Activity::Busy => "busy",
            Activity::Idle => "idle",
            Activity::Waiting => "waiting",
            Activity::Unseen => "unseen",
            Activity::Background => "background",
            Activity::Unknown => "unknown",
        }
    }

    /// The activity a session file's `status` and `waitingFor` fields assert.
    /// - `shell` means the turn ended while a background shell still runs, so it
    ///   is `Idle` here. The poll loop then reads the transcript to decide
    ///   whether that work makes the session `Background`.
    /// - `waiting` is `Waiting`, except for "dialog open". The user can open a
    ///   dialog themselves, so it does not show that Claude needs them.
    ///
    /// `Unknown` means the file doesn't say, and the poll loop then infers the
    /// activity from the transcript.
    fn from_status(status: Option<&str>, waiting_for: Option<&str>) -> Activity {
        match status {
            Some("busy") => Activity::Busy,
            Some("idle" | "shell") => Activity::Idle,
            Some("waiting") if waiting_for != Some("dialog open") => Activity::Waiting,
            _ => Activity::Unknown,
        }
    }

    /// The activity a hook event asserts, if any.
    /// - `Notification` → blocked on the user (`Waiting`). The ipc layer drops
    ///   the idle nag (`idle_prompt`) before it gets here, because a finished
    ///   turn doesn't need the user. The VS Code extension
    ///   owns its prompt UX and suppresses *this* hook, so VS Code sessions never
    ///   see it — but they DO fire the lifecycle/activity hooks below.
    /// - `UserPromptSubmit` / `PostToolUse` → a turn is in progress (`Busy`).
    /// - `PreToolUse` → `Busy`, unless the tool blocks for the user (a question:
    ///   `BLOCKING_TOOLS`), which is `Waiting` — surfacing it the instant it's
    ///   asked rather than waiting for the transcript poll to notice.
    /// - `Stop` → the turn finished (`Idle`).
    ///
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
    /// The repo `cwd` sits in — the key the panel groups rows under. For a
    /// linked worktree this is the main checkout, so a repo's worktree sessions
    /// share one heading. `None` when no `.git` exists above the folder, and the
    /// panel then groups by the folder itself. Poll-derived and refreshed each
    /// cycle like `cwd`, so the actor doesn't re-stamp it. See `crate::repo`.
    pub repo_root: Option<String>,
    /// The repository's name, or `None` outside a repository. The panel puts
    /// this repository's sessions on other PCs under the same heading by it.
    /// Refreshed each cycle with `repo_root`. See `crate::repo`.
    pub project: Option<String>,
    /// The linked worktree `cwd` sits in, with its branch, or `None` outside a
    /// worktree. Refreshed each cycle with `repo_root`.
    pub worktree: Option<crate::repo::Worktree>,
    pub host: String,
    pub name: Option<String>,
    /// The conversation's auto-generated title — the latest `aiTitle` from the
    /// session's transcript — or `None` before Claude Code produces one. Poll-
    /// derived (read throttled by the inferencer) and refreshed on the snapshot
    /// each cycle like `cwd`/`name`, so it isn't actor-owned and needs no re-stamp.
    pub ai_title: Option<String>,
    /// User-set name override (right-click a session → Rename). Wins over
    /// `ai_title`/`name` in the displayed name. Actor-owned and in-memory like
    /// `muted`: the poll layer always emits `None` and the actor re-stamps the
    /// real value, so a poll refresh can't clobber it. Lasts the session's
    /// lifetime, not across app restarts.
    pub custom_name: Option<String>,
    pub activity: Activity,
    pub status_raw: Option<String>,
    /// Poll-derived: does this session have background work still running, per
    /// the transcript (see `jsonl_infer::scan_background`)? `None` when this poll
    /// did not read the transcript, which happens while a CLI or dock session's
    /// `status` says "busy" or that a prompt is open. The actor then keeps the value it
    /// already has, usually the one the `Stop` hook set. After a turn ends with
    /// background work, Claude Code can leave `status` at either value, so
    /// treating "not read" as "nothing running" would undo the hook's answer.
    ///
    /// An internal carrier from the poll thread to the actor: the actor folds it
    /// into the displayed `activity` (`Idle` becomes `Background`), so the
    /// frontend reads it off `activity`. `#[serde(skip)]` keeps it off the wire.
    #[serde(skip)]
    pub bg_outstanding: Option<bool>,
    pub updated_at: Option<i64>,
    pub version: Option<String>,
    pub kind: Option<String>,
    pub started_at: Option<i64>,
    /// The IDE window hosting this session (Phase 1d), resolved once at
    /// discovery and cached. `None` for CLI/Desktop/SDK sessions or when no
    /// window could be resolved.
    pub ide: Option<crate::win::IdeWindow>,
    /// The dock-managed embedded terminal hosting this session, when its parent
    /// chain reaches one of our shell PIDs. Resolved once at discovery (before
    /// — and instead of — the IDE walk) and cached; such sessions display host
    /// "Dock" and focus by showing the terminal viewport, not a Win32 window.
    pub dock_terminal_id: Option<String>,
    /// User muted notifications for this session (Phase 4). Actor-owned: the poll
    /// layer always emits `false` and the actor re-stamps the real value onto each
    /// refreshed snapshot, exactly like the cached `ide` window above. In-memory
    /// only — mute lasts the session's lifetime, not across app restarts.
    pub muted: bool,
    /// Per-session override for "does this session's plan open the plan window?".
    /// `None` follows `Settings::plan_review_scope`. Actor-owned and in-memory
    /// like `muted`: the poll layer always emits `None` and the actor re-stamps.
    pub plan_review: Option<bool>,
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

/// The weekly limit that applies only to Fable models. It comes from
/// `refresh::fable`, because the status line does not report it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct FableUsage {
    pub window: RateWindow,
    /// When the reading was taken, epoch ms.
    pub ts: i64,
}

/// Account-level plan usage, last reported by any session's status line. Unlike
/// `SessionSnapshot` this is global (the subscription quota is shared across
/// sessions), so the actor keeps exactly one — newest report wins.
#[derive(Debug, Clone, serde::Serialize)]
pub struct UsageState {
    pub five_hour: Option<RateWindow>,
    pub seven_day: Option<RateWindow>,
    /// `None` until the first reading, and for an account with no Fable limit.
    /// `ts` and `session_id` below do not describe it.
    pub fable: Option<FableUsage>,
    /// Producer wall-clock of the report, epoch ms (the envelope `ts`).
    pub ts: i64,
    /// Session that reported it. Diagnostic only — the values are account-wide.
    pub session_id: Option<String>,
}

impl UsageState {
    /// True when the status-line readings (not the timestamp) match. `fable` is
    /// not compared, because the actor emits each new one itself. The actor's emit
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
    let activity = Activity::from_status(raw.status.as_deref(), raw.waiting_for.as_deref());
    let host = host_from_entrypoint(&raw.entrypoint);
    SessionSnapshot {
        pid: raw.pid,
        host,
        activity,
        // Actor-owned; the poll layer always emits the neutral value and the
        // actor re-stamps the real one (same contract as `muted`).
        plan_review: None,
        name: raw.name,
        // Filled in by the poll loop (needs the transcript); the bare session
        // file never carries it. `custom_name` is actor-owned (re-stamped).
        ai_title: None,
        custom_name: None,
        status_raw: raw.status,
        // Filled in by the poll loop after this (needs the transcript); the bare
        // session file never carries it.
        bg_outstanding: None,
        updated_at: raw.updated_at,
        version: raw.version,
        kind: raw.kind,
        started_at: raw.started_at,
        session_id: raw.session_id,
        cwd: raw.cwd,
        // Filled in by the poll loop, which owns the resolver's cache.
        repo_root: None,
        project: None,
        worktree: None,
        // Resolved by the actor at discovery (needs the PID + Win32); the poll
        // layer only knows the session file.
        ide: None,
        dock_terminal_id: None,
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

/// Collapse poll records that share a session id down to the freshest one,
/// returning the survivors plus the set of duplicated ids (for change-gated
/// logging).
///
/// Why duplicates exist: session files are per-PROCESS (named by pid), but a
/// conversation resumed in a second process (`/resume`, `claude --resume`)
/// keeps its session id — so while the first process still runs, two live
/// files claim one id. Verified live 2026-06-10: the actor's by-id map then
/// got rewritten twice per cycle by records with different states, flapping
/// Waiting↔Idle every 2.5s and re-toasting "done" every debounce window. One
/// record per id — the most recently active process — keeps the entry stable.
fn dedupe_by_session(
    records: Vec<SessionSnapshot>,
) -> (Vec<SessionSnapshot>, std::collections::HashSet<String>) {
    // Freshness: latest state change wins; started_at then pid break ties
    // deterministically so the winner can't alternate between equal records.
    fn freshness(s: &SessionSnapshot) -> (i64, i64, u32) {
        (s.updated_at.unwrap_or(0), s.started_at.unwrap_or(0), s.pid)
    }

    let mut best: std::collections::HashMap<String, SessionSnapshot> = std::collections::HashMap::new();
    let mut dupes = std::collections::HashSet::new();
    for snap in records {
        match best.get(&snap.session_id) {
            Some(cur) => {
                dupes.insert(snap.session_id.clone());
                if freshness(&snap) > freshness(cur) {
                    best.insert(snap.session_id.clone(), snap);
                }
            }
            None => {
                best.insert(snap.session_id.clone(), snap);
            }
        }
    }
    (best.into_values().collect(), dupes)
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
    refresh_registry: crate::refresh::RefreshRegistry,
    shell_pids: crate::term::ShellPids,
) -> WatcherTx {
    let (tx, rx) = std::sync::mpsc::channel::<WatcherMsg>();

    // Actor: the single owner of the canonical session map. All transition
    // logging + frontend emits happen here, fed by both producers below.
    // `fable` asks for a Fable reading when a usage report arrives.
    // `shell_pids` is the dock-terminal association surface, read at discovery;
    // `refresh_registry` is the hidden usage-refresh session ids it filters out.
    let fable = crate::refresh::fable::FableProbe::start(&app, tx.clone());
    // The `refresh_usage` command asks for a reading through this state.
    app.manage(fable.clone());
    {
        let app = app.clone();
        std::thread::spawn(move || {
            actor::run(app, rx, registry, usage_registry, refresh_registry, fable, shell_pids)
        });
    }

    // Poll thread: scan + liveness every cycle, then hand the alive set to the
    // actor. A plain OS thread (not async): liveness is a sync Win32 call and
    // per-cycle work is trivial, so tokio buys nothing here.
    let poll_tx = tx.clone();
    std::thread::spawn(move || {
        let Some(claude_dir) = crate::paths::claude_dir(&app) else {
            logging::log("FATAL: cannot resolve the Claude config dir");
            return;
        };
        let sessions_dir = claude_dir.join("sessions");
        // Tertiary channel: recovers Busy/Idle for sessions that don't write
        // `status` (VS Code / Desktop / SDK) by tailing their transcript.
        let mut inferencer = jsonl_infer::Inferencer::new(claude_dir.join("projects"));
        // Which repo each session's folder belongs to — the panel's grouping key.
        // Cached per cwd inside, so this is one directory walk per distinct folder
        // for the life of the app, not one per session per cycle.
        let mut repos = crate::repo::RepoResolver::new();
        // Duplicate-id sets from the previous cycle, to log only on change.
        let mut last_dupes: std::collections::HashSet<String> = std::collections::HashSet::new();
        // Usage re-poll: the helper overwrites this snapshot on every Status
        // report from any session — even when that session's live pipe write
        // timed out, or when an IDE-hosted session reports too rarely to keep
        // the live feed warm. Account usage is the same global quota regardless
        // of which session reported it, so re-feeding the freshest snapshot when
        // it changes on disk keeps the strip current instead of frozen on the
        // last report that happened to reach the live pipe. Tracked by mtime so
        // an unchanged snapshot isn't re-fed every cycle.
        let usage_snapshot = claude_dir.join("claude-dock-usage.json");
        let mut last_usage_mtime: Option<std::time::SystemTime> = None;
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
                // The file doesn't settle the activity (no `status`, as in some
                // IDE-hosted sessions, or a value we can't map) → try transcript
                // inference. This rides the poll activity+timestamp slot, so the
                // actor fuses it like a `status` value. The same read also reports
                // whether a background task is still running.
                if snap.activity == Activity::Unknown {
                    if let Some((activity, bg, ts)) =
                        inferencer.analyze(&snap.session_id, &snap.cwd)
                    {
                        snap.activity = activity;
                        // A file with a `status` keeps its own `updatedAt`. Two
                        // processes can share one transcript, so its mtime would
                        // make the wrong one look freshest in dedupe_by_session.
                        if snap.status_raw.is_none() {
                            snap.updated_at = Some(ts);
                        }
                        snap.bg_outstanding = Some(bg);
                    }
                } else if snap.activity == Activity::Idle {
                    // Status-bearing session (CLI/dock) whose turn ended: the
                    // `status` field can't tell "done" from "waiting on a background
                    // task". Check the transcript only now — an idle session's
                    // transcript stops changing, so this is one mtime-cached stat,
                    // not the global tailing the design forbids for busy sessions.
                    if let Some((_, bg, _)) =
                        inferencer.analyze(&snap.session_id, &snap.cwd)
                    {
                        snap.bg_outstanding = Some(bg);
                    }
                }
                // The conversation title, for every session (the activity reads
                // above skip busy CLI/dock ones). Throttled inside the inferencer,
                // so this is ~one tail read per session per TITLE_REFRESH.
                snap.ai_title = inferencer.title(&snap.session_id, &snap.cwd);
                let repo = repos.root_of(&snap.cwd);
                snap.worktree = repo.as_ref().and_then(|r| r.worktree.clone());
                snap.project = repo.as_ref().map(|r| r.project.clone());
                snap.repo_root = repo.map(|r| r.root);
                alive.push(snap);
            }

            // Bound the inference caches to the live set so they don't grow
            // across a long-running session.
            let live_ids: std::collections::HashSet<String> =
                alive.iter().map(|s| s.session_id.clone()).collect();
            inferencer.retain_alive(&live_ids);
            let live_cwds: std::collections::HashSet<String> =
                alive.iter().map(|s| s.cwd.clone()).collect();
            repos.retain_live(&live_cwds);

            // Collapse duplicate session ids to one record (see dedupe_by_session
            // for why duplicates exist at all). Log only when the duplicate set
            // changes — this holds for many cycles and must not spam every 2.5s.
            let (alive, dupes) = dedupe_by_session(alive);
            if dupes != last_dupes {
                if !dupes.is_empty() {
                    logging::log(&format!(
                        "(session id(s) claimed by multiple live processes; showing \
                         the freshest of each: {})",
                        dupes.iter().cloned().collect::<Vec<_>>().join(", ")
                    ));
                }
                last_dupes = dupes;
            }

            if poll_tx.send(WatcherMsg::Poll(alive)).is_err() {
                break; // actor gone → app shutting down
            }

            // Re-feed the usage snapshot when it changed since the last cycle.
            // Routed through the normal handler so it's parsed/reconciled/gated
            // exactly like a live Status event (its original `ts` rides along —
            // a stale report shows as stale, never as freshly current).
            if let Ok(mtime) = std::fs::metadata(&usage_snapshot).and_then(|m| m.modified()) {
                if last_usage_mtime != Some(mtime) {
                    last_usage_mtime = Some(mtime);
                    if let Ok(content) = std::fs::read_to_string(&usage_snapshot) {
                        let line = content.trim();
                        if !line.is_empty() {
                            crate::ipc::process_event_line(&app, "USAGE-REPOLL", line, &poll_tx);
                        }
                    }
                }
            }

            std::thread::sleep(POLL_INTERVAL);
        }
    });

    tx
}

#[cfg(test)]
mod tests {
    #[test]
    fn from_status_maps_every_status_claude_code_writes() {
        let act = Activity::from_status;
        assert_eq!(act(Some("busy"), None), Activity::Busy);
        assert_eq!(act(Some("idle"), None), Activity::Idle);
        assert_eq!(act(Some("shell"), None), Activity::Idle);
        assert_eq!(act(Some("waiting"), Some("input needed")), Activity::Waiting);
        assert_eq!(act(Some("waiting"), None), Activity::Waiting);
        // These leave the answer to the transcript.
        assert_eq!(act(Some("waiting"), Some("dialog open")), Activity::Unknown);
        assert_eq!(act(Some("a-future-status"), None), Activity::Unknown);
        assert_eq!(act(None, None), Activity::Unknown);
    }

    use super::{dedupe_by_session, summarize, Activity, SessionSnapshot};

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

    fn snap(session_id: &str, pid: u32, updated_at: Option<i64>) -> SessionSnapshot {
        SessionSnapshot {
            plan_review: None,
            pid,
            session_id: session_id.into(),
            cwd: "C:\\x".into(),
            repo_root: None,
            project: None,
            worktree: None,
            host: "CLI".into(),
            name: None,
            ai_title: None,
            custom_name: None,
            activity: Activity::Idle,
            status_raw: None,
            bg_outstanding: None,
            updated_at,
            version: None,
            kind: None,
            started_at: None,
            ide: None,
            dock_terminal_id: None,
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

    #[test]
    fn dedupe_keeps_the_freshest_record_per_session_id() {
        // The live failure mode: a conversation resumed in a second process —
        // two files, one id, the resumed (fresher) process must win.
        let (out, dupes) = dedupe_by_session(vec![
            snap("s1", 74512, Some(100)),
            snap("s1", 84504, Some(200)),
            snap("s2", 111, Some(50)),
        ]);
        assert_eq!(out.len(), 2);
        let s1 = out.iter().find(|s| s.session_id == "s1").unwrap();
        assert_eq!(s1.pid, 84504, "fresher updated_at must win");
        assert_eq!(dupes.len(), 1);
        assert!(dupes.contains("s1"));
    }

    #[test]
    fn dedupe_is_order_independent_and_tie_breaks_deterministically() {
        // Same updated_at: the higher pid wins regardless of arrival order, so
        // the winner can't alternate between cycles (that alternation was the
        // toast-spam bug).
        let (a, _) = dedupe_by_session(vec![snap("s", 1, Some(100)), snap("s", 2, Some(100))]);
        let (b, _) = dedupe_by_session(vec![snap("s", 2, Some(100)), snap("s", 1, Some(100))]);
        assert_eq!(a[0].pid, 2);
        assert_eq!(b[0].pid, 2);
    }

    #[test]
    fn dedupe_passes_unique_records_through_untouched() {
        let (out, dupes) =
            dedupe_by_session(vec![snap("a", 1, None), snap("b", 2, Some(5))]);
        assert_eq!(out.len(), 2);
        assert!(dupes.is_empty());
    }
}
