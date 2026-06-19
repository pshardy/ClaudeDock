// Watcher actor: the single owner of the canonical session map.
//
// Two producers feed it over one channel:
//   - the poll thread sends `Poll(snapshots)` every cycle (discovery + liveness
//     + poll-derived activity); poll is authoritative for *membership*.
//   - the hook IPC layer sends `Hook(signal)` the instant an event arrives; a
//     hook is authoritative for *activity* on IDE-hosted sessions, which omit
//     `status` and would otherwise read as Unknown forever.
//
// The actor fuses the two per session_id (freshest real signal wins; `Unknown`
// is "no opinion"), logs every STARTED/CHANGE/ENDED transition, and emits the
// fused list to the frontend. Centralizing all transition logic here means
// exactly one place decides a session's state — no shared locks, no poll-vs-hook
// race, and a hook can flip state immediately instead of waiting for the next
// 2.5s poll (the push-latency the Phase 1 gate is about).

use super::{short_cwd, Activity, RateWindow, SessionSnapshot, UsageState};
use crate::logging;
use crate::state::{SessionRegistry, UsageRegistry};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;
use tauri::{AppHandle, Emitter, Manager, Runtime};

pub type WatcherTx = std::sync::mpsc::Sender<WatcherMsg>;

/// For IDE-hosted (VS Code) sessions, how long a `Busy` hook stays authoritative
/// over a conflicting transcript `Idle`. Hooks fire on every prompt / tool /
/// turn-end, so a gap longer than this means the session has genuinely gone quiet
/// (or hooks were lost) and the transcript is the better guess by then.
const HOOK_STALE_MS: i64 = 90_000;

/// A subagent that hasn't fired a tool hook for this long is no longer counted
/// as active. Agents call tools far more often than this while alive, so a quiet
/// gap means done (its turn's `Stop` clears the set anyway) or abandoned.
const AGENT_STALE_MS: i64 = 90_000;

/// How long an ended session stays in the "recently ended" list, and how many
/// tombstones we keep at most (newest first).
const ENDED_RETENTION_MS: i64 = 10 * 60_000;
const ENDED_CAP: usize = 8;

/// Per-session status reports that arrived before discovery expire after this
/// (e.g. the startup usage snapshot naming a session that's no longer running).
const PENDING_STATUS_TTL_MS: i64 = 10 * 60_000;

/// Hooks buffered for an undiscovered session, per session (replay can burst).
const PENDING_HOOKS_CAP: usize = 64;

/// Messages into the actor.
pub enum WatcherMsg {
    /// One poll cycle's worth of sessions whose process is confirmed alive.
    Poll(Vec<SessionSnapshot>),
    /// One hook event, distilled to what fusion needs.
    Hook(HookSignal),
    /// User toggled notification muting for a session (Phase 4). Routed through
    /// the actor so it stays the single writer of the session map.
    SetMuted { session_id: String, muted: bool },
    /// User set or cleared a session's name override (right-click → Rename).
    /// Routed through the actor so it stays the single writer of the session map;
    /// `None` clears the override (display reverts to the conversation title).
    SetName { session_id: String, custom_name: Option<String> },
    /// User dismissed "recently ended" tombstones: `Some(id)` drops that one,
    /// `None` clears them all. Actor-owned like the rest of the list, so it can
    /// only ever come back if the same session_id genuinely ends again.
    DismissEnded { session_id: Option<String> },
    /// An account-usage report parsed from a status-line (`Status`) event.
    /// Account-global, not per-session — the actor keeps one, newest wins.
    Usage(UsageState),
    /// Per-session readings off the same status-line payload: which model the
    /// session runs and how full its context window is.
    SessionStatus(SessionStatus),
}

/// A hook event reduced to the fields the actor fuses on.
pub struct HookSignal {
    pub session_id: String,
    pub event: String,
    pub ts: i64,
    /// For tool events (`PreToolUse`/`PostToolUse`), the `tool_name` from the
    /// payload — lets `PreToolUse` tell a blocking tool (a question) from
    /// ordinary work. `None` for non-tool events.
    pub tool_name: Option<String>,
    /// Bounded human-readable text the event carries — the submitted prompt,
    /// the notification message, the last assistant line, a pending question,
    /// or the SessionEnd reason. Already summarized to one line by the ipc layer.
    pub detail: Option<String>,
    /// For tool events fired from inside a subagent, its `agent_id`. Main-loop
    /// tool calls never carry one (verified against live hook history), so
    /// presence is the subagent discriminator.
    pub agent_id: Option<String>,
    /// Did this session leave a background task running? Computed by the ipc layer
    /// from the hook's `transcript_path`, but only for the `Stop` event (turn-end
    /// is the only edge that matters) — `None` for every other event, which leaves
    /// the actor's stored flag untouched. Lets the toast be suppressed at the exact
    /// turn-end instant instead of waiting for the next poll to notice.
    pub bg_outstanding: Option<bool>,
}

/// Model + context readings one session's status line reported.
pub struct SessionStatus {
    pub session_id: String,
    pub model: Option<String>,
    pub context_pct: Option<f64>,
    /// Envelope ts, epoch ms.
    pub ts: i64,
}

/// Canonical per-session state: the latest poll snapshot beside the latest hook
/// signal, kept separately so we can re-fuse whenever either side updates.
/// `snap.activity` always holds the *fused* (displayed) value.
struct Fused {
    snap: SessionSnapshot,
    poll_activity: Activity,
    poll_ts: Option<i64>,
    hook_activity: Option<Activity>,
    hook_ts: Option<i64>,
    /// IDE window resolved once at discovery (Phase 1d). The process tree is
    /// stable for a session's life, so we cache it here and stamp it onto each
    /// refreshed snapshot rather than re-walking every poll.
    ide: Option<crate::win::IdeWindow>,
    /// Dock terminal hosting this session, resolved once at discovery (checked
    /// before the IDE walk — a dock shell never has an IDE above it). Cached
    /// and stamped like `ide`; also rewrites the displayed host to "Dock".
    dock_terminal_id: Option<String>,
    /// User mute flag (Phase 4). Like `ide`, this is actor-owned state stamped
    /// onto each refreshed snapshot so a poll cycle can't clobber it.
    muted: bool,
    /// User name override (right-click → Rename). Actor-owned and stamped like
    /// `muted`; wins over the poll-derived `ai_title`/`name` in the display.
    custom_name: Option<String>,
    /// Last *raw* fused activity (Busy/Idle/Unknown, pre-latch). Kept so we can
    /// detect the Busy→Idle "turn just finished" edge that arms the VS Code
    /// "awaiting your input" latch below.
    raw_activity: Activity,
    /// The "awaiting your input" latch for IDE-hosted, status-less (VS Code)
    /// sessions. Set when a turn finishes while you're not looking at the IDE
    /// window; surfaces as `Waiting` (and fires the toast). Cleared when you
    /// acknowledge — the IDE window becomes foreground (incl. clicking the row to
    /// focus it) — or when new work starts. Always false for other session kinds.
    awaiting_input: bool,
    /// Background task still running for this session? Fed by the poll snapshot
    /// every cycle and refreshed at the `Stop` hook (closing the gap before the
    /// next poll). `resolve_display` reads it to turn a turn-end into `Background`
    /// instead of `Idle`/`Waiting`, suppressing the "done — your move" toast.
    bg_outstanding: bool,
    /// Hook-fed content (see the `SessionSnapshot` fields of the same names).
    /// Actor-owned like `ide`/`muted`: re-stamped onto each refreshed snapshot.
    current_task: Option<String>,
    waiting_message: Option<String>,
    last_reply: Option<String>,
    /// When the *displayed* activity last changed (epoch ms).
    activity_since: Option<i64>,
    /// Status-line readings for this session.
    model: Option<String>,
    context_pct: Option<f64>,
    status_ts: Option<i64>,
    /// Active subagents: agent_id → last tool-hook ts (epoch ms). Pruned by
    /// staleness each poll; cleared outright when the turn ends.
    agents: HashMap<String, i64>,
    /// SessionEnd `reason`, kept for the tombstone this session may become.
    end_reason: Option<String>,
}

impl Fused {
    /// Re-stamp every actor-owned field onto the (possibly poll-refreshed)
    /// snapshot. One place, so a new field can't be forgotten at one of the
    /// refresh sites. Does not touch `activity` (set by the caller from
    /// `resolve_display`) or the tombstone fields (set at removal).
    fn stamp(&mut self) {
        self.snap.ide = self.ide.clone();
        self.snap.dock_terminal_id = self.dock_terminal_id.clone();
        // Dock-hosted sessions display as such; without this rewrite every poll
        // refresh would reset the host back to the entrypoint's "CLI".
        if self.dock_terminal_id.is_some() {
            self.snap.host = "Dock".to_string();
        }
        self.snap.muted = self.muted;
        self.snap.custom_name = self.custom_name.clone();
        self.snap.current_task = self.current_task.clone();
        self.snap.waiting_message = self.waiting_message.clone();
        self.snap.last_reply = self.last_reply.clone();
        self.snap.activity_since = self.activity_since;
        self.snap.model = self.model.clone();
        self.snap.context_pct = self.context_pct;
        self.snap.status_ts = self.status_ts;
        self.snap.agents = self.agents.len() as u32;
    }
}

/// Hooks that arrived before the poll loop discovered their session, buffered in
/// arrival order and replayed at discovery — so a session adopted mid-flight gets
/// its task / message / agent set, not just the last activity. Bounded.
struct PendingHooks {
    signals: Vec<HookSignal>,
}

/// Recompute a session's displayed activity, maintaining the "awaiting your
/// input" latch. Mutates `f.raw_activity` and `f.awaiting_input`.
///
/// Why a latch instead of a pure map: when a turn finishes (`Stop` → Idle) while
/// you're not looking, we want to surface a *transient* `Waiting` ("finished,
/// your move") and raise the toast on that edge. Two independent reasons it can't
/// be a pure map. A VS Code (`claude-vscode`) session writes no `status`, and the
/// extension suppresses Claude's `Notification` hook, so a plain `Stop` is the
/// only "done" signal it gives us. And for CLI/dock sessions the *only other*
/// "done → notify" signal is Claude Code's idle-prompt `Notification`, which it
/// holds for ~60s — so without this latch a finished CLI/dock turn wouldn't toast
/// until a minute after you could already see it was done (the very lag this
/// latch removes). The synthesized `Waiting` stays transient: a finished turn
/// you've already seen, or one already done when the app started, must read
/// `Idle`. So we flag it only on the real Busy→Idle edge while the session isn't
/// attended, and clear it the moment you attend it (focus its IDE window, or
/// select its dock terminal in the shown viewport) or new work starts. (An
/// explicit question — AskUserQuestion/ExitPlanMode — is a *real* `Waiting` via
/// the `PreToolUse` hook or inference, not this latch.)
fn resolve_display<R: Runtime>(app: &AppHandle<R>, f: &mut Fused) -> Activity {
    let raw = fuse(f);
    let prev_raw = std::mem::replace(&mut f.raw_activity, raw.clone());

    // Which sessions get the done-edge latch: anything with a status stream
    // (CLI, dock) or a resolved window (VS Code, Rider). Desktop/SDK have neither,
    // so they pass raw activity through. Read ide/dock from the `Fused` fields,
    // NOT `snap`: the poll path replaces `snap` wholesale and calls this *before*
    // `stamp()` restores ide/dock onto it, so `snap.ide`/`snap.dock_terminal_id`
    // are transiently `None` here every cycle. `status_raw` rides the poll snap so
    // it's safe to read from `snap`.
    let should_latch =
        f.snap.status_raw.is_some() || f.ide.is_some() || f.dock_terminal_id.is_some();
    let attended = should_latch && session_attended(app, f);

    // The latch may only arm on a *hook*-sourced Idle (the Stop hook): a
    // transcript- or status-inferred Idle is too noisy to trust as "the turn
    // finished" (it flaps to Idle mid-turn, e.g. right after UserPromptSubmit).
    let idle_from_hook = matches!(f.hook_activity, Some(Activity::Idle));
    let (latch, display) = update_latch(
        &prev_raw,
        &raw,
        should_latch,
        attended,
        idle_from_hook,
        f.awaiting_input,
    );
    f.awaiting_input = latch;

    let display = bg_overlay(display, f.bg_outstanding, f.waiting_message.is_some());
    if display == Activity::Background {
        // A turn-end with background work outstanding is "still running, you can
        // type", not "needs you" — it must never hold the attention latch.
        f.awaiting_input = false;
    }
    display
}

/// Fold the background-task overlay onto a freshly-resolved display state. A turn
/// that ended while a background task is still running isn't "done — your move",
/// so it must neither toast nor latch: a plain finish (`Idle`) and the synthetic
/// done-latch / idle-nag `Waiting` both become `Background`. The one `Waiting`
/// that survives is a *real* attention request — a question / permission / plan,
/// which carries a `has_ask` (`waiting_message`): you genuinely are needed even
/// mid-background-work, so it stays `Waiting` and notifies. Everything else
/// (`Busy`, `Unknown`, no outstanding task) passes through untouched.
fn bg_overlay(display: Activity, bg_outstanding: bool, has_ask: bool) -> Activity {
    if bg_outstanding
        && (display == Activity::Idle || (display == Activity::Waiting && !has_ask))
    {
        Activity::Background
    } else {
        display
    }
}

/// Whether the user is currently looking at `f`'s session — so a finished turn
/// shouldn't flag for attention (and a flagged one should clear). Dock sessions:
/// their terminal is selected in the shown viewport. Windowed sessions (VS
/// Code/Rider): the IDE window is foreground. A bare CLI session (no window we
/// track) is never attendable, so it always flags on finish. Reads the cached
/// `Fused` fields, which are populated in both the poll and hook paths (unlike
/// `snap`, see `resolve_display`).
fn session_attended<R: Runtime>(app: &AppHandle<R>, f: &Fused) -> bool {
    if let Some(tid) = &f.dock_terminal_id {
        return app
            .try_state::<crate::term::TermManager>()
            .map(|mgr| mgr.is_attended(app, tid))
            .unwrap_or(false);
    }
    if let Some(w) = &f.ide {
        return crate::win::is_foreground(w.hwnd);
    }
    false
}

/// Pure latch transition — the testable core of `resolve_display`. Returns the
/// new latch value and the activity to display. `should_latch` gates the whole
/// mechanism (Desktop/SDK pass raw through). `attended` is whether you're already
/// looking at the session (IDE foreground / dock terminal selected). `idle_from_hook`
/// is true only when the current Idle came from the Stop hook; the latch arms on
/// the Busy→Idle edge only then, since a transcript/status Idle can be a mid-turn
/// pause.
fn update_latch(
    prev_raw: &Activity,
    raw: &Activity,
    should_latch: bool,
    attended: bool,
    idle_from_hook: bool,
    latch: bool,
) -> (bool, Activity) {
    if !should_latch {
        return (false, raw.clone());
    }
    let new_latch = if *raw == Activity::Busy {
        // Working (or you just responded) — nothing is pending.
        false
    } else if *raw == Activity::Idle && *prev_raw == Activity::Busy && idle_from_hook {
        // Turn just finished *per the Stop hook* (the reliable turn-end signal):
        // flag for attention unless you're already looking.
        !attended
    } else if latch && attended {
        // Still flagged, but you've now attended the session — acknowledged.
        false
    } else {
        latch
    };
    let display = if new_latch {
        Activity::Waiting
    } else {
        raw.clone()
    };
    (new_latch, display)
}

/// Fuse a session's poll + hook state into one activity. IDE-hosted sessions
/// (VS Code: a resolved window but no `status`) get the surgical anti-flap rule;
/// CLI/Rider fuse purely by recency.
fn fuse(f: &Fused) -> Activity {
    let ide_jsonl = f.snap.ide.is_some() && f.snap.status_raw.is_none();
    fuse_activity(
        &f.poll_activity,
        f.poll_ts,
        f.hook_activity.as_ref(),
        f.hook_ts,
        ide_jsonl,
    )
}

/// The fusion rule. Freshest real signal wins; `Unknown` counts as "no opinion"
/// and never beats a real state. A missing timestamp sorts oldest (ts=0). On an
/// exact-ts tie the hook wins, since hooks are the primary channel. The one
/// exception is the `ide_jsonl` anti-flap guard below. Kept scalar (no
/// `Fused`/`SessionSnapshot`) so it is directly unit-testable.
fn fuse_activity(
    poll: &Activity,
    poll_ts: Option<i64>,
    hook: Option<&Activity>,
    hook_ts: Option<i64>,
    ide_jsonl: bool,
) -> Activity {
    // Surgical anti-flap rule for IDE-hosted (VS Code) sessions: a transcript
    // `Idle` must never override a still-fresh `Busy` hook. The transcript tail is
    // unreliable for "done" (VS Code splits a message into per-block records and
    // labels tool calls `end_turn`) and its timestamp is the file mtime — always
    // "now" — so plain recency would let that fake Idle beat the correct hook every
    // cycle. Trust the hook only while it's fresh; once it's older than
    // HOOK_STALE_MS the session has genuinely gone quiet and the transcript wins.
    if ide_jsonl
        && *poll == Activity::Idle
        && hook == Some(&Activity::Busy)
        && poll_ts.unwrap_or(0).saturating_sub(hook_ts.unwrap_or(0)) <= HOOK_STALE_MS
    {
        return Activity::Busy;
    }
    let candidates = [
        (poll.clone(), poll_ts.unwrap_or(0), false),
        (
            hook.cloned().unwrap_or(Activity::Unknown),
            hook_ts.unwrap_or(0),
            true,
        ),
    ];
    let mut best: Option<(Activity, i64, bool)> = None;
    for (act, ts, is_hook) in candidates {
        if act == Activity::Unknown {
            continue;
        }
        let better = match &best {
            None => true,
            Some((_, best_ts, best_is_hook)) => {
                ts > *best_ts || (ts == *best_ts && is_hook && !*best_is_hook)
            }
        };
        if better {
            best = Some((act, ts, is_hook));
        }
    }
    best.map(|(a, _, _)| a).unwrap_or(Activity::Unknown)
}

/// Even with unchanged readings, re-emit usage at this cadence (while reports
/// flow) so the panel's "as of" timestamp stays honest without per-tick emits.
const USAGE_HEARTBEAT_MS: i64 = 60_000;

/// Everything the actor owns, grouped so the apply_* functions share one
/// signature instead of a growing parameter list.
struct ActorState {
    sessions: HashMap<String, Fused>,
    pending: HashMap<String, PendingHooks>,
    pending_status: HashMap<String, SessionStatus>,
    /// Recently ended sessions (tombstones), newest first. Emitted alongside the
    /// live list with `ended_at` set; the panel shows them in a collapsed group.
    ended: Vec<SessionSnapshot>,
    usage: Option<UsageState>,
    usage_emitted_ts: i64,
    /// Waiting-session count last pushed to the tray badge, to skip redundant
    /// icon swaps.
    tray_waiting: usize,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Run the actor loop. Returns only when every sender has dropped (app shutdown).
pub fn run<R: Runtime>(
    app: AppHandle<R>,
    rx: Receiver<WatcherMsg>,
    registry: SessionRegistry,
    usage_registry: UsageRegistry,
    shell_pids: crate::term::ShellPids,
) {
    let mut st = ActorState {
        sessions: HashMap::new(),
        pending: HashMap::new(),
        pending_status: HashMap::new(),
        ended: Vec::new(),
        usage: None,
        usage_emitted_ts: 0,
        tray_waiting: 0,
    };

    while let Ok(msg) = rx.recv() {
        match msg {
            WatcherMsg::Poll(snapshots) => {
                apply_poll(&app, &mut st, snapshots, &registry, &shell_pids)
            }
            WatcherMsg::Hook(sig) => apply_hook(&app, &mut st, sig, &registry),
            WatcherMsg::SetMuted { session_id, muted } => {
                apply_set_muted(&app, &mut st, session_id, muted, &registry)
            }
            WatcherMsg::SetName { session_id, custom_name } => {
                apply_set_name(&app, &mut st, session_id, custom_name, &registry)
            }
            WatcherMsg::DismissEnded { session_id } => {
                apply_dismiss_ended(&app, &mut st, session_id, &registry)
            }
            WatcherMsg::Usage(new) => {
                apply_usage(&app, &mut st.usage, &mut st.usage_emitted_ts, new, &usage_registry)
            }
            WatcherMsg::SessionStatus(stat) => apply_session_status(&app, &mut st, stat, &registry),
        }
    }
    logging::log("watcher actor stopped (all producers dropped)");
}

/// Reconcile one rate-limit window across reports. The account quota only
/// accrues within a window — it falls solely at the `resets_at` boundary — yet a
/// status line carries whatever figure that session had cached, which can lag.
/// So a long-idle session finishing pushes a *lower, older* number that arrives
/// *after* a fresher, higher one and, taken at face value, drags the panel down.
/// Keying off the reset boundary tells a genuine rollover (accept the drop) from
/// a stale cache (reject it).
///
/// Returns the window to keep and whether `new` supplied it — the latter feeds
/// the staleness clock, so a rejected stale report can't pose as a fresh reading.
fn merge_window(old: Option<&RateWindow>, new: Option<&RateWindow>) -> (Option<RateWindow>, bool) {
    match (old, new) {
        (None, None) => (None, false),
        (None, Some(n)) => (Some(n.clone()), true),
        // A report silent on this window says nothing new about it.
        (Some(o), None) => (Some(o.clone()), false),
        (Some(o), Some(n)) => {
            let accept = match (o.resets_at, n.resets_at) {
                // Window rolled over (boundary moved forward): trust the reset,
                // even though the percentage falls.
                (Some(a), Some(b)) if b > a => true,
                // A reset boundary earlier than the one we hold is a report from
                // before a rollover we've already recorded — drop it.
                (Some(a), Some(b)) if b < a => false,
                // Same window, or reset time unknown: usage is monotonic, so only
                // a non-decreasing reading is real; a lower one is a stale cache.
                _ => n.used_percentage >= o.used_percentage,
            };
            if accept {
                (Some(n.clone()), true)
            } else {
                (Some(o.clone()), false)
            }
        }
    }
}

/// Pure core of `apply_usage`: fold `new` onto `prev`, keeping the higher reading
/// in each window and holding the prior "as of" when `new` adds nothing fresh.
fn reconcile_usage(prev: Option<&UsageState>, new: &UsageState) -> UsageState {
    let (five_hour, fresh_five) =
        merge_window(prev.and_then(|u| u.five_hour.as_ref()), new.five_hour.as_ref());
    let (seven_day, fresh_seven) =
        merge_window(prev.and_then(|u| u.seven_day.as_ref()), new.seven_day.as_ref());
    // A report counts as "adopted" when it contributed a reading to either
    // window (or is the first one). Only then do the timestamp and reporting
    // session advance; a wholly-stale report leaves them where they were so the
    // strip dims rather than claiming the held number is current.
    let adopted = fresh_five || fresh_seven || prev.is_none();
    UsageState {
        five_hour,
        seven_day,
        ts: if adopted {
            prev.map_or(new.ts, |p| new.ts.max(p.ts))
        } else {
            prev.map_or(new.ts, |p| p.ts)
        },
        session_id: if adopted {
            new.session_id.clone()
        } else {
            prev.and_then(|p| p.session_id.clone())
        },
    }
}

/// Fold in one usage report. Rather than overwrite (freshest *arrival* isn't the
/// freshest *reading* — see `merge_window`), reconcile against the last value.
/// The registry mirror gets the reconciled value (so `get_usage` seeds with the
/// trusted number, not a stale-low one); the frontend event fires when the
/// readings changed — or on the heartbeat, so a long busy stretch with static
/// percentages still refreshes the panel's staleness clock.
fn apply_usage<R: Runtime>(
    app: &AppHandle<R>,
    last: &mut Option<UsageState>,
    emitted_ts: &mut i64,
    new: UsageState,
    registry: &UsageRegistry,
) {
    let merged = reconcile_usage(last.as_ref(), &new);
    let changed = last.as_ref().is_none_or(|old| !old.same_readings(&merged));
    *registry.lock().unwrap_or_else(|p| p.into_inner()) = Some(merged.clone());
    if changed {
        logging::log(&format!(
            "USAGE   5h={} wk={} (session={})",
            fmt_window(&merged.five_hour),
            fmt_window(&merged.seven_day),
            merged.session_id.as_deref().unwrap_or("?"),
        ));
    }
    if changed || merged.ts.saturating_sub(*emitted_ts) >= USAGE_HEARTBEAT_MS {
        let _ = app.emit("usage-update", &merged);
        *emitted_ts = merged.ts;
    }
    *last = Some(merged);
}

fn fmt_window(w: &Option<RateWindow>) -> String {
    match w {
        Some(w) => format!("{:.1}%", w.used_percentage),
        None => "-".into(),
    }
}

/// Apply one poll cycle. Poll is the membership authority: any session not in
/// this set has ended (process dead or file gone) and becomes a tombstone.
fn apply_poll<R: Runtime>(
    app: &AppHandle<R>,
    st: &mut ActorState,
    snapshots: Vec<SessionSnapshot>,
    registry: &SessionRegistry,
    shell_pids: &crate::term::ShellPids,
) {
    let now = now_ms();
    let mut seen: HashSet<String> = HashSet::new();

    for snap in snapshots {
        let id = snap.session_id.clone();
        seen.insert(id.clone());
        let poll_activity = snap.activity.clone();
        let poll_ts = snap.updated_at;
        let poll_bg = snap.bg_outstanding;

        match st.sessions.get_mut(&id) {
            Some(f) => {
                // A session id can change process hands: resuming a
                // conversation in a new process keeps the id but moves the
                // PID. The cached host resolution is per-PID, so re-resolve —
                // this is how a conversation resumed *into* a dock terminal
                // picks up its Dock tag (and drops a stale IDE window).
                let pid_changed = f.snap.pid != snap.pid;
                if pid_changed {
                    f.dock_terminal_id = crate::term::find_dock_terminal(snap.pid, shell_pids);
                    f.ide = if f.dock_terminal_id.is_some() {
                        None
                    } else {
                        crate::win::resolve_ide_window(snap.pid, &snap.cwd)
                    };
                }
                let before = f.snap.activity.clone();
                f.snap = snap; // refresh all poll-derived fields
                f.poll_activity = poll_activity;
                f.poll_ts = poll_ts;
                f.bg_outstanding = poll_bg;
                if pid_changed {
                    log_resolve(f);
                }
                // Drop subagents that stopped reporting (tool hooks are chatty,
                // so a quiet AGENT_STALE_MS means done or abandoned).
                f.agents
                    .retain(|_, ts| now.saturating_sub(*ts) <= AGENT_STALE_MS);
                let after = resolve_display(app, f);
                if before != after {
                    // The poll timestamp is the real state-change instant for
                    // CLI sessions (`updatedAt`); fall back to now.
                    f.activity_since = Some(poll_ts.unwrap_or(now));
                }
                f.stamp(); // re-stamp actor-owned fields onto the fresh snapshot
                f.snap.activity = after.clone();
                if before != after {
                    log_change(f, &before, &after, "poll");
                    maybe_notify(app, &before, &after, &f.snap);
                }
            }
            None => {
                // Resolve the host once, here at discovery. Dock terminals are
                // checked first (their shells never sit under an IDE, so the
                // walks are mutually exclusive); otherwise resolve the hosting
                // IDE window, passing the cwd so IDEs that host multiple
                // project windows in one process (Rider) resolve to *this*
                // session's window.
                let dock_terminal_id = crate::term::find_dock_terminal(snap.pid, shell_pids);
                let ide = if dock_terminal_id.is_some() {
                    None
                } else {
                    crate::win::resolve_ide_window(snap.pid, &snap.cwd)
                };
                let mut f = Fused {
                    snap,
                    poll_activity,
                    poll_ts,
                    hook_activity: None,
                    hook_ts: None,
                    ide,
                    dock_terminal_id,
                    muted: false,
                    custom_name: None,
                    // A session discovered already-finished must NOT flag Waiting
                    // (the "old loaded session" case): starting from Unknown means
                    // there's no Busy→Idle edge here, so the latch stays clear.
                    raw_activity: Activity::Unknown,
                    awaiting_input: false,
                    bg_outstanding: poll_bg,
                    current_task: None,
                    waiting_message: None,
                    last_reply: None,
                    activity_since: None,
                    model: None,
                    context_pct: None,
                    status_ts: None,
                    agents: HashMap::new(),
                    end_reason: None,
                };
                // Replay hooks that beat us to discovery — activity and content
                // alike, in arrival order (last activity-bearing one wins).
                if let Some(p) = st.pending.remove(&id) {
                    for sig in p.signals {
                        if let Some(act) =
                            Activity::from_hook(&sig.event, sig.tool_name.as_deref())
                        {
                            f.hook_activity = Some(act);
                            f.hook_ts = Some(sig.ts);
                        }
                        if let Some(bg) = sig.bg_outstanding {
                            f.bg_outstanding = bg;
                        }
                        apply_hook_content(&mut f, &sig.event, sig.detail, sig.agent_id, sig.ts);
                    }
                }
                // ...and a status report that did the same.
                if let Some(stat) = st.pending_status.remove(&id) {
                    if stat.model.is_some() {
                        f.model = stat.model;
                    }
                    if stat.context_pct.is_some() {
                        f.context_pct = stat.context_pct;
                    }
                    f.status_ts = Some(stat.ts);
                }
                let display = resolve_display(app, &mut f);
                if display != Activity::Unknown {
                    // Best-known instant the state was entered: freshest signal.
                    f.activity_since = match (f.hook_ts, f.poll_ts) {
                        (Some(h), Some(p)) => Some(h.max(p)),
                        (h, p) => h.or(p).or(Some(now)),
                    };
                }
                f.stamp();
                f.snap.activity = display;
                log_started(&f);
                log_resolve(&f);
                // A session discovered already Waiting (an adopted pending hook)
                // is a fresh edge into Waiting from nothing.
                maybe_notify(app, &Activity::Unknown, &f.snap.activity.clone(), &f.snap);
                st.sessions.insert(id, f);
            }
        }
    }

    let gone: Vec<String> = st
        .sessions
        .keys()
        .filter(|k| !seen.contains(*k))
        .cloned()
        .collect();
    for id in gone {
        if let Some(mut f) = st.sessions.remove(&id) {
            log_ended(&f, &id);
            crate::notify::dispatcher::on_gone(&id);
            // Keep it around briefly as a tombstone: a session that vanished
            // while you were away still shows up as "recently ended" instead of
            // silently disappearing from the panel.
            f.stamp();
            f.snap.ended_at = Some(now);
            f.snap.end_reason = f.end_reason.clone();
            st.ended.insert(0, f.snap);
        }
    }
    // A returning session_id (e.g. /resume) replaces its tombstone; old or
    // excess tombstones age out.
    st.ended.retain(|s| !seen.contains(&s.session_id));
    st.ended
        .retain(|s| now.saturating_sub(s.ended_at.unwrap_or(0)) <= ENDED_RETENTION_MS);
    st.ended.truncate(ENDED_CAP);
    // Status reports for sessions that never materialized expire too.
    st.pending_status
        .retain(|_, s| now.saturating_sub(s.ts) <= PENDING_STATUS_TTL_MS);

    emit(app, st, registry);
}

/// Fold a hook's content into a session: what's being worked on, what it's
/// blocked on, what it last said, which subagents are active. Returns true when
/// any displayed field changed (part of the caller's emit gate).
fn apply_hook_content(
    f: &mut Fused,
    event: &str,
    detail: Option<String>,
    agent_id: Option<String>,
    ts: i64,
) -> bool {
    fn assign(slot: &mut Option<String>, v: Option<String>, changed: &mut bool) {
        if v.is_some() && *slot != v {
            *slot = v;
            *changed = true;
        }
    }
    fn clear(slot: &mut Option<String>, changed: &mut bool) {
        if slot.is_some() {
            *slot = None;
            *changed = true;
        }
    }

    let mut changed = false;
    match event {
        "UserPromptSubmit" => {
            // A new turn: this is now the task, nothing is pending, and the
            // previous turn's subagents are history.
            assign(&mut f.current_task, detail, &mut changed);
            clear(&mut f.waiting_message, &mut changed);
            if !f.agents.is_empty() {
                f.agents.clear();
                changed = true;
            }
        }
        "Notification" => assign(&mut f.waiting_message, detail, &mut changed),
        "Stop" => {
            assign(&mut f.last_reply, detail, &mut changed);
            clear(&mut f.waiting_message, &mut changed);
            if !f.agents.is_empty() {
                f.agents.clear();
                changed = true;
            }
        }
        "PreToolUse" | "PostToolUse" => {
            if let Some(id) = agent_id {
                // Subagent chatter: feeds the active-agent count. It must NOT
                // clear a "needs your permission" message the main loop raised —
                // background agents keep working while you're being asked.
                let n = f.agents.len();
                f.agents.insert(id, ts);
                changed |= f.agents.len() != n;
                // A blocking tool surfaced from inside an agent still asks YOU.
                assign(&mut f.waiting_message, detail, &mut changed);
            } else if detail.is_some() {
                // Main-loop blocking tool (question / plan review): the ask.
                assign(&mut f.waiting_message, detail, &mut changed);
            } else {
                // Ordinary main-loop work resumed — a stale ask no longer applies.
                clear(&mut f.waiting_message, &mut changed);
            }
        }
        _ => {}
    }
    changed
}

/// Apply one hook event. May flip activity immediately (no poll wait) and emit.
fn apply_hook<R: Runtime>(
    app: &AppHandle<R>,
    st: &mut ActorState,
    sig: HookSignal,
    registry: &SessionRegistry,
) {
    // SessionEnd: the session is wrapping up. Membership stays poll-driven (the
    // process can briefly outlive the hook), so we only clear the hook overlay,
    // remember the reason for the tombstone, and let poll-absence log the ENDED.
    if sig.event == "SessionEnd" {
        st.pending.remove(&sig.session_id);
        let mut changed = false;
        if let Some(f) = st.sessions.get_mut(&sig.session_id) {
            f.end_reason = sig.detail.clone();
            let before = f.snap.activity.clone();
            f.hook_activity = None;
            f.hook_ts = None;
            let after = resolve_display(app, f);
            if before != after {
                f.activity_since = Some(sig.ts);
            }
            f.stamp();
            f.snap.activity = after.clone();
            if before != after {
                log_change(f, &before, &after, "hook");
                changed = true;
            }
        }
        if changed {
            emit(app, st, registry);
        }
        return;
    }

    // SessionStart asserts no activity and carries no content — nothing to fuse.
    let activity = Activity::from_hook(&sig.event, sig.tool_name.as_deref());
    if activity.is_none() && sig.detail.is_none() && sig.agent_id.is_none() {
        return;
    }

    let mut should_emit = false;
    match st.sessions.get_mut(&sig.session_id) {
        Some(f) => {
            // Refresh the background flag at the turn-end instant (the ipc layer
            // sets it only for `Stop`), so the latch/notify decision just below
            // sees the truth without waiting for the next poll.
            if let Some(bg) = sig.bg_outstanding {
                f.bg_outstanding = bg;
            }
            let mut changed =
                apply_hook_content(f, &sig.event, sig.detail, sig.agent_id, sig.ts);
            let before = f.snap.activity.clone();
            let mut after = before.clone();
            if let Some(activity) = activity {
                f.hook_activity = Some(activity);
                f.hook_ts = Some(sig.ts);
                after = resolve_display(app, f);
            }
            if before != after {
                f.activity_since = Some(sig.ts);
            }
            f.stamp();
            f.snap.activity = after.clone();
            if before != after {
                log_change(f, &before, &after, "hook");
                maybe_notify(app, &before, &after, &f.snap);
                changed = true;
            }
            should_emit = changed;
        }
        None => {
            // Hook beat poll discovery — buffer it (bounded) for the fold-in.
            let p = st
                .pending
                .entry(sig.session_id.clone())
                .or_insert_with(|| PendingHooks { signals: Vec::new() });
            if p.signals.len() >= PENDING_HOOKS_CAP {
                p.signals.remove(0);
            }
            p.signals.push(sig);
        }
    }
    if should_emit {
        emit(app, st, registry);
    }
}

/// Fold one session's status-line readings (model, context fill) into its
/// snapshot. Display granularity is whole percent, so sub-point context drift
/// doesn't wake the frontend; the poll's regular emits carry `status_ts` along
/// for staleness either way.
fn apply_session_status<R: Runtime>(
    app: &AppHandle<R>,
    st: &mut ActorState,
    stat: SessionStatus,
    registry: &SessionRegistry,
) {
    let mut changed = false;
    match st.sessions.get_mut(&stat.session_id) {
        Some(f) => {
            let bucket = |p: Option<f64>| p.map(|v| v.round() as i64);
            if stat.model.is_some() && f.model != stat.model {
                f.model = stat.model.clone();
                changed = true;
            }
            if stat.context_pct.is_some() && bucket(f.context_pct) != bucket(stat.context_pct) {
                f.context_pct = stat.context_pct;
                changed = true;
            }
            f.status_ts = Some(stat.ts);
            f.stamp();
            if changed {
                logging::log(&format!(
                    "STATUS  session={} model={} ctx={}",
                    stat.session_id,
                    f.model.as_deref().unwrap_or("?"),
                    f.context_pct
                        .map(|p| format!("{}%", p.round() as i64))
                        .unwrap_or_else(|| "?".into()),
                ));
            }
        }
        None => {
            // Status line ticked before discovery (or the startup snapshot named
            // a session that's gone) — hold it for the poll loop, TTL-bounded.
            st.pending_status.insert(stat.session_id.clone(), stat);
        }
    }
    if changed {
        emit(app, st, registry);
    }
}

/// Toggle a session's mute flag (Phase 4). Mute is forward-looking: it never
/// recalls a toast already shown, only suppresses future ones (the dispatcher
/// reads `snap.muted`). Re-emits so the panel reflects the new flag at once.
/// No-ops if the session is gone or already in the requested state.
fn apply_set_muted<R: Runtime>(
    app: &AppHandle<R>,
    st: &mut ActorState,
    session_id: String,
    muted: bool,
    registry: &SessionRegistry,
) {
    let mut changed = false;
    match st.sessions.get_mut(&session_id) {
        Some(f) if f.muted != muted => {
            f.muted = muted;
            f.snap.muted = muted;
            logging::log(&format!(
                "MUTE    session={session_id} muted={muted} ({})",
                short_cwd(&f.snap.cwd)
            ));
            changed = true;
        }
        Some(_) => {} // already in the requested state — nothing to do
        None => logging::log(&format!(
            "MUTE    session={session_id} muted={muted} (no such session)"
        )),
    }
    if changed {
        emit(app, st, registry);
    }
}

/// Set or clear a session's user name override (right-click → Rename). Actor-
/// owned like mute, so the command routes here to keep the actor the single
/// writer. `None` clears the override (display reverts to the conversation title
/// / folder). Re-emits so the panel reflects it at once; no-ops if the session is
/// gone or already in the requested state. A dock terminal hosting the session
/// shares its name — the frontend mirrors the rename to `term_rename`, so this
/// only owns the session side.
fn apply_set_name<R: Runtime>(
    app: &AppHandle<R>,
    st: &mut ActorState,
    session_id: String,
    custom_name: Option<String>,
    registry: &SessionRegistry,
) {
    let mut changed = false;
    match st.sessions.get_mut(&session_id) {
        Some(f) if f.custom_name != custom_name => {
            f.custom_name = custom_name.clone();
            f.snap.custom_name = custom_name.clone();
            logging::log(&format!(
                "RENAME  session={session_id} name={:?} ({})",
                custom_name.as_deref().unwrap_or(""),
                short_cwd(&f.snap.cwd)
            ));
            changed = true;
        }
        Some(_) => {} // already in the requested state — nothing to do
        None => logging::log(&format!(
            "RENAME  session={session_id} (no such session)"
        )),
    }
    if changed {
        emit(app, st, registry);
    }
}

/// Drop "recently ended" tombstones the user dismissed — one by id, or all when
/// `session_id` is `None`. Re-emits only when something actually left the list.
/// A dismissed entry won't reappear: tombstones are only re-added when a *live*
/// session disappears, and a dismissed one is no longer live.
fn apply_dismiss_ended<R: Runtime>(
    app: &AppHandle<R>,
    st: &mut ActorState,
    session_id: Option<String>,
    registry: &SessionRegistry,
) {
    let before = st.ended.len();
    match &session_id {
        Some(id) => st.ended.retain(|s| &s.session_id != id),
        None => st.ended.clear(),
    }
    if st.ended.len() != before {
        logging::log(&format!(
            "ENDED   dismissed {} ({before} -> {})",
            session_id.as_deref().unwrap_or("all"),
            st.ended.len()
        ));
        emit(app, st, registry);
    }
}

/// Fire a notification when a session *enters* the Waiting state (the edge, not
/// the level), and close its notify episode when it resumes work. Centralized so
/// every transition site shares one rule. Entering Busy resets the per-episode
/// toast dedupe so the *next* turn-end toasts again — without it, the dispatcher
/// would only ever toast a session once for its whole lifetime.
fn maybe_notify<R: Runtime>(
    app: &AppHandle<R>,
    before: &Activity,
    after: &Activity,
    snap: &SessionSnapshot,
) {
    if *after == Activity::Waiting && *before != Activity::Waiting {
        crate::notify::dispatcher::on_waiting(app, snap);
    } else if *after == Activity::Busy {
        crate::notify::dispatcher::on_active(&snap.session_id);
    }
}

fn emit<R: Runtime>(app: &AppHandle<R>, st: &mut ActorState, registry: &SessionRegistry) {
    // One owned list serves both consumers: the frontend event and the shared
    // registry that commands resolve sessions from. The clone is cheap (a few
    // entries per ~2.5s cycle). Tombstones ride along with `ended_at` set; the
    // registry keeps them too so a clicked "recently ended" row can still focus
    // its (possibly still-open) IDE window.
    let mut list: Vec<SessionSnapshot> = st.sessions.values().map(|f| f.snap.clone()).collect();
    list.extend(st.ended.iter().cloned());
    let _ = app.emit("sessions-update", &list);
    *registry.lock().unwrap_or_else(|p| p.into_inner()) = list;

    // Tray attention: a badge while anything waits (insight with the panel
    // closed). Only touch the tray when the count actually changes.
    let waiting = st
        .sessions
        .values()
        .filter(|f| f.snap.activity == Activity::Waiting)
        .count();
    if waiting != st.tray_waiting {
        st.tray_waiting = waiting;
        crate::tray::set_attention(app, waiting);
    }
}

fn log_started(f: &Fused) {
    logging::log(&format!(
        "STARTED pid={} {} [{}] v={} activity={:?} name={:?} ({})",
        f.snap.pid,
        short_cwd(&f.snap.cwd),
        f.snap.host,
        f.snap.version.as_deref().unwrap_or("?"),
        f.snap.activity,
        f.snap.name,
        f.snap.session_id,
    ));
}

fn log_change(f: &Fused, old: &Activity, new: &Activity, via: &str) {
    logging::log(&format!(
        "CHANGE  pid={} {} [{}] {:?} -> {:?} via={}",
        f.snap.pid,
        short_cwd(&f.snap.cwd),
        f.snap.host,
        old,
        new,
        via,
    ));
}

fn log_resolve(f: &Fused) {
    if let Some(tid) = &f.dock_terminal_id {
        logging::log(&format!(
            "RESOLVE session={} -> dock terminal {tid}",
            f.snap.session_id,
        ));
        return;
    }
    match &f.ide {
        Some(w) => logging::log(&format!(
            "RESOLVE session={} -> {} hwnd=0x{:X} ide_pid={} \"{}\"",
            f.snap.session_id, w.host, w.hwnd, w.pid, w.title,
        )),
        None => logging::log(&format!(
            "RESOLVE session={} -> no IDE window (host={}, focus disabled)",
            f.snap.session_id, f.snap.host,
        )),
    }
}

fn log_ended(f: &Fused, id: &str) {
    logging::log(&format!(
        "ENDED   pid={} {} [{}] ({})",
        f.snap.pid,
        short_cwd(&f.snap.cwd),
        f.snap.host,
        id,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    // fuse_activity signature: (poll, poll_ts, hook, hook_ts, ide_jsonl).
    #[test]
    fn ide_session_gets_state_from_hook() {
        // The core case: IDE-hosted session never writes `status` (poll=Unknown),
        // so the hook is the only signal.
        let got = fuse_activity(&Activity::Unknown, None, Some(&Activity::Waiting), Some(100), true);
        assert_eq!(got, Activity::Waiting);
    }

    #[test]
    fn ide_session_without_hook_is_unknown() {
        // No poll status, no hook yet → honestly Unknown, never guessed.
        let got = fuse_activity(&Activity::Unknown, None, None, None, true);
        assert_eq!(got, Activity::Unknown);
    }

    #[test]
    fn fresher_poll_beats_older_hook() {
        // CLI session: poll status is newer than a stale hook → poll wins.
        let got =
            fuse_activity(&Activity::Busy, Some(200), Some(&Activity::Waiting), Some(100), false);
        assert_eq!(got, Activity::Busy);
    }

    #[test]
    fn fresher_hook_beats_older_poll() {
        let got =
            fuse_activity(&Activity::Idle, Some(100), Some(&Activity::Waiting), Some(200), false);
        assert_eq!(got, Activity::Waiting);
    }

    #[test]
    fn exact_tie_prefers_hook() {
        // Equal timestamps: the primary channel (hook) wins.
        let got =
            fuse_activity(&Activity::Busy, Some(100), Some(&Activity::Idle), Some(100), false);
        assert_eq!(got, Activity::Idle);
    }

    #[test]
    fn unknown_poll_never_beats_real_hook_even_if_newer() {
        // Unknown is "no opinion": a newer Unknown poll must not clobber a real
        // hook state.
        let got =
            fuse_activity(&Activity::Unknown, Some(999), Some(&Activity::Waiting), Some(100), false);
        assert_eq!(got, Activity::Waiting);
    }

    #[test]
    fn poll_only_when_no_hook() {
        let got = fuse_activity(&Activity::Busy, Some(100), None, None, false);
        assert_eq!(got, Activity::Busy);
    }

    #[test]
    fn ide_poll_idle_does_not_override_fresh_hook_busy() {
        // THE anti-flap fix: VS Code transcript flips to a fake Idle (always-fresh
        // mtime) mid-turn; a still-fresh Busy hook must win so we don't flap/notify.
        let got =
            fuse_activity(&Activity::Idle, Some(1000), Some(&Activity::Busy), Some(900), true);
        assert_eq!(got, Activity::Busy);
        // The same combination on a CLI session (ide_jsonl=false) is plain recency.
        let cli =
            fuse_activity(&Activity::Idle, Some(1000), Some(&Activity::Busy), Some(900), false);
        assert_eq!(cli, Activity::Idle);
    }

    #[test]
    fn ide_stale_hook_busy_yields_to_poll_idle() {
        // Once the Busy hook is older than HOOK_STALE_MS the session is genuinely
        // quiet, so a fresh transcript Idle takes over (no stuck-Busy).
        let got = fuse_activity(
            &Activity::Idle,
            Some(900 + HOOK_STALE_MS + 1),
            Some(&Activity::Busy),
            Some(900),
            true,
        );
        assert_eq!(got, Activity::Idle);
    }

    #[test]
    fn ide_poll_waiting_still_surfaces_over_hook_busy() {
        // The guard is Idle-only: a transcript Waiting (a pending question) must
        // still surface over a Busy hook (feature: question → Waiting in VS Code).
        let got =
            fuse_activity(&Activity::Waiting, Some(1000), Some(&Activity::Busy), Some(900), true);
        assert_eq!(got, Activity::Waiting);
    }

    // The done-edge latch: update_latch(prev_raw, raw, should_latch, attended,
    // idle_from_hook, latch). Host-agnostic — VS Code, CLI, and dock all latch
    // (should_latch=true); only Desktop/SDK pass raw through (should_latch=false).
    #[test]
    fn latch_non_latching_sessions_display_raw_unchanged() {
        use Activity::*;
        // Desktop/SDK (should_latch=false): never latched, raw passes through.
        assert_eq!(update_latch(&Busy, &Idle, false, false, false, false), (false, Idle));
        assert_eq!(update_latch(&Busy, &Idle, false, false, false, true), (false, Idle));
    }

    #[test]
    fn latch_arms_on_finish_edge_when_not_attended() {
        use Activity::*;
        // Busy→Idle via the Stop hook while you're NOT looking → Waiting (toast
        // edge). Same for any latching host: VS Code, CLI, dock.
        assert_eq!(update_latch(&Busy, &Idle, true, false, true, false), (true, Waiting));
    }

    #[test]
    fn latch_does_not_arm_on_transcript_idle() {
        use Activity::*;
        // THE false-notification fix: a Busy→Idle edge whose Idle is NOT from the
        // Stop hook (idle_from_hook=false) must not arm — the transcript flips to a
        // fake Idle mid-turn, which used to fire a spurious "ready" toast.
        assert_eq!(update_latch(&Busy, &Idle, true, false, false, false), (false, Idle));
    }

    #[test]
    fn latch_stays_clear_on_finish_edge_when_foreground() {
        use Activity::*;
        // Busy→Idle (hook) while you ARE looking → stays Idle, no flag, no toast.
        assert_eq!(update_latch(&Busy, &Idle, true, true, true, false), (false, Idle));
    }

    #[test]
    fn latch_not_armed_for_session_discovered_already_idle() {
        use Activity::*;
        // The "old loaded session": no Busy→Idle edge (prev is Unknown) → Idle,
        // even if the idle is hook-sourced.
        assert_eq!(update_latch(&Unknown, &Idle, true, false, true, false), (false, Idle));
    }

    #[test]
    fn latch_clears_when_you_look_at_the_window() {
        use Activity::*;
        // Latched Waiting, still idle, but now the IDE is foreground → acknowledged.
        assert_eq!(update_latch(&Idle, &Idle, true, true, false, true), (false, Idle));
        // Until then it persists across idle cycles.
        assert_eq!(update_latch(&Idle, &Idle, true, false, false, true), (true, Waiting));
    }

    #[test]
    fn latch_clears_when_new_work_starts() {
        use Activity::*;
        // You responded (or Claude resumed) → Busy clears the latch.
        assert_eq!(update_latch(&Idle, &Busy, true, false, false, true), (false, Busy));
    }

    // The background overlay: bg_overlay(display, bg_outstanding, has_ask).
    #[test]
    fn bg_overlay_only_rewrites_turn_end_states_when_a_task_runs() {
        use Activity::*;
        // No outstanding task → everything passes through untouched.
        assert_eq!(bg_overlay(Idle, false, false), Idle);
        assert_eq!(bg_overlay(Waiting, false, false), Waiting);
        assert_eq!(bg_overlay(Busy, false, false), Busy);

        // Outstanding task: a plain finish and the synthetic/idle-nag Waiting
        // (no real ask) both fold into Background — no toast, no latch.
        assert_eq!(bg_overlay(Idle, true, false), Background);
        assert_eq!(bg_overlay(Waiting, true, false), Background);

        // A *real* attention request (carries a waiting_message) stays Waiting
        // and still notifies, even with background work outstanding.
        assert_eq!(bg_overlay(Waiting, true, true), Waiting);

        // Active work and unknown are never background — only turn-end states are.
        assert_eq!(bg_overlay(Busy, true, false), Busy);
        assert_eq!(bg_overlay(Unknown, true, false), Unknown);
    }

    // The usage emit gate: `UsageState::same_readings` ignores the timestamp.
    fn usage(five: Option<(f64, Option<i64>)>, week: Option<(f64, Option<i64>)>, ts: i64) -> UsageState {
        let win = |w: Option<(f64, Option<i64>)>| {
            w.map(|(used_percentage, resets_at)| RateWindow {
                used_percentage,
                resets_at,
            })
        };
        UsageState {
            five_hour: win(five),
            seven_day: win(week),
            ts,
            session_id: None,
        }
    }

    #[test]
    fn usage_same_readings_ignores_timestamp_and_reporter() {
        let a = usage(Some((23.5, Some(100))), Some((41.2, Some(200))), 1_000);
        let b = usage(Some((23.5, Some(100))), Some((41.2, Some(200))), 99_000);
        assert!(a.same_readings(&b));
    }

    #[test]
    fn usage_readings_differ_on_percentage_reset_or_window_presence() {
        let base = usage(Some((23.5, Some(100))), Some((41.2, Some(200))), 0);
        // Percentage moved.
        assert!(!base.same_readings(&usage(Some((24.0, Some(100))), Some((41.2, Some(200))), 0)));
        // Window rolled over (same %, new reset instant).
        assert!(!base.same_readings(&usage(Some((23.5, Some(999))), Some((41.2, Some(200))), 0)));
        // A window appeared/disappeared.
        assert!(!base.same_readings(&usage(Some((23.5, Some(100))), None, 0)));
    }

    #[test]
    fn reconcile_rejects_a_stale_low_report_within_the_same_window() {
        // The bug this fixes: a long-running session finishes and reports the
        // figure it cached earlier (50%) *after* a fresher session reported 60%
        // for the same window (same reset instant). The held value must not drop.
        let held = usage(Some((60.0, Some(100))), Some((40.0, Some(200))), 1_000);
        let stale = usage(Some((50.0, Some(100))), Some((30.0, Some(200))), 5_000);
        let out = reconcile_usage(Some(&held), &stale);
        assert_eq!(out.five_hour.unwrap().used_percentage, 60.0);
        assert_eq!(out.seven_day.unwrap().used_percentage, 40.0);
        // Nothing fresh adopted → the "as of" clock holds, so the strip can dim.
        assert_eq!(out.ts, 1_000);
    }

    #[test]
    fn reconcile_accepts_a_higher_reading_and_advances_the_clock() {
        let held = usage(Some((60.0, Some(100))), Some((40.0, Some(200))), 1_000);
        let higher = usage(Some((63.0, Some(100))), Some((40.0, Some(200))), 5_000);
        let out = reconcile_usage(Some(&held), &higher);
        assert_eq!(out.five_hour.unwrap().used_percentage, 63.0);
        assert_eq!(out.ts, 5_000, "a real update advances the staleness clock");
    }

    #[test]
    fn reconcile_accepts_the_drop_when_the_window_rolls_over() {
        // New reset instant (200 > 100) ⇒ the window reset; the low number is real.
        let held = usage(Some((95.0, Some(100))), None, 1_000);
        let rolled = usage(Some((2.0, Some(200))), None, 5_000);
        let out = reconcile_usage(Some(&held), &rolled);
        let w = out.five_hour.unwrap();
        assert_eq!(w.used_percentage, 2.0);
        assert_eq!(w.resets_at, Some(200));
        assert_eq!(out.ts, 5_000);
    }

    #[test]
    fn reconcile_keeps_a_window_a_report_is_silent_on() {
        // A report carrying only the 5h window must not wipe the weekly one.
        let held = usage(Some((60.0, Some(100))), Some((40.0, Some(200))), 1_000);
        let partial = usage(Some((61.0, Some(100))), None, 5_000);
        let out = reconcile_usage(Some(&held), &partial);
        assert_eq!(out.five_hour.unwrap().used_percentage, 61.0);
        assert_eq!(out.seven_day.unwrap().used_percentage, 40.0);
    }

    #[test]
    fn reconcile_takes_the_first_report_wholesale() {
        let first = usage(Some((12.0, Some(100))), Some((8.0, Some(200))), 5_000);
        let out = reconcile_usage(None, &first);
        assert_eq!(out.five_hour.unwrap().used_percentage, 12.0);
        assert_eq!(out.ts, 5_000);
    }

    #[test]
    fn from_hook_maps_lifecycle_and_activity_events() {
        use Activity::*;
        // Blocked-on-user and turn-end.
        assert_eq!(Activity::from_hook("Notification", None), Some(Waiting));
        assert_eq!(Activity::from_hook("Stop", None), Some(Idle));
        // Turn in progress.
        assert_eq!(Activity::from_hook("UserPromptSubmit", None), Some(Busy));
        assert_eq!(Activity::from_hook("PostToolUse", Some("Bash")), Some(Busy));
        // PreToolUse is tool-aware: a blocking tool is Waiting, others Busy.
        assert_eq!(Activity::from_hook("PreToolUse", Some("Bash")), Some(Busy));
        assert_eq!(
            Activity::from_hook("PreToolUse", Some("AskUserQuestion")),
            Some(Waiting)
        );
        assert_eq!(
            Activity::from_hook("PreToolUse", Some("ExitPlanMode")),
            Some(Waiting)
        );
        assert_eq!(Activity::from_hook("PreToolUse", None), Some(Busy));
        // Discovery-only / removal / unknown assert nothing.
        assert_eq!(Activity::from_hook("SessionStart", None), None);
        assert_eq!(Activity::from_hook("SessionEnd", None), None);
        assert_eq!(Activity::from_hook("Whatever", None), None);
    }

    // apply_hook_content: the per-session content rules.
    fn test_fused() -> Fused {
        Fused {
            snap: SessionSnapshot {
                pid: 1,
                session_id: "s".into(),
                cwd: "C:\\x\\y".into(),
                host: "CLI".into(),
                name: None,
                ai_title: None,
                custom_name: None,
                activity: Activity::Unknown,
                status_raw: None,
                bg_outstanding: false,
                updated_at: None,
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
            },
            poll_activity: Activity::Unknown,
            poll_ts: None,
            hook_activity: None,
            hook_ts: None,
            ide: None,
            dock_terminal_id: None,
            muted: false,
            custom_name: None,
            raw_activity: Activity::Unknown,
            awaiting_input: false,
            bg_outstanding: false,
            current_task: None,
            waiting_message: None,
            last_reply: None,
            activity_since: None,
            model: None,
            context_pct: None,
            status_ts: None,
            agents: HashMap::new(),
            end_reason: None,
        }
    }

    #[test]
    fn stamp_mirrors_dock_terminal_and_rewrites_host() {
        // A poll refresh replaces `snap` wholesale (host reverts to the
        // entrypoint's "CLI"); stamp() must restore both the association and
        // the displayed host.
        let mut f = test_fused();
        f.dock_terminal_id = Some("t1".into());
        f.snap.host = "CLI".into();
        f.stamp();
        assert_eq!(f.snap.dock_terminal_id.as_deref(), Some("t1"));
        assert_eq!(f.snap.host, "Dock");

        // Without an association the host is left alone.
        let mut g = test_fused();
        g.snap.host = "CLI".into();
        g.stamp();
        assert_eq!(g.snap.dock_terminal_id, None);
        assert_eq!(g.snap.host, "CLI");
    }

    #[test]
    fn content_prompt_sets_task_clears_ask_and_last_turns_agents() {
        let mut f = test_fused();
        f.waiting_message = Some("Claude is waiting for your input".into());
        f.agents.insert("a1".into(), 10);
        let changed = apply_hook_content(
            &mut f,
            "UserPromptSubmit",
            Some("fix the flaky test".into()),
            None,
            20,
        );
        assert!(changed);
        assert_eq!(f.current_task.as_deref(), Some("fix the flaky test"));
        assert_eq!(f.waiting_message, None, "answered — the ask is gone");
        assert!(f.agents.is_empty(), "a new turn retires the old agents");
    }

    #[test]
    fn content_stop_records_reply_and_clears_ask_and_agents() {
        let mut f = test_fused();
        f.waiting_message = Some("permission to use Bash".into());
        f.agents.insert("a1".into(), 10);
        let changed = apply_hook_content(
            &mut f,
            "Stop",
            Some("Committed as f235c1d.".into()),
            None,
            20,
        );
        assert!(changed);
        assert_eq!(f.last_reply.as_deref(), Some("Committed as f235c1d."));
        assert_eq!(f.waiting_message, None);
        assert!(f.agents.is_empty());
    }

    #[test]
    fn content_subagent_tools_count_agents_but_never_clear_the_ask() {
        let mut f = test_fused();
        f.waiting_message = Some("Claude needs your permission to use Bash".into());
        // Two distinct agents reporting → count 2, ask untouched.
        assert!(apply_hook_content(&mut f, "PreToolUse", None, Some("a1".into()), 10));
        assert!(apply_hook_content(&mut f, "PostToolUse", None, Some("a2".into()), 11));
        assert_eq!(f.agents.len(), 2);
        assert!(f.waiting_message.is_some(), "agent chatter must not clear it");
        // Same agent again: refreshes its timestamp, nothing displayed changes.
        assert!(!apply_hook_content(&mut f, "PostToolUse", None, Some("a1".into()), 12));
        assert_eq!(f.agents.get("a1"), Some(&12));
        // A main-loop tool resuming work DOES clear the stale ask.
        assert!(apply_hook_content(&mut f, "PostToolUse", None, None, 13));
        assert_eq!(f.waiting_message, None);
    }

    #[test]
    fn content_blocking_question_sets_the_ask() {
        let mut f = test_fused();
        let changed = apply_hook_content(
            &mut f,
            "PreToolUse",
            Some("Which auth method should we use?".into()),
            None,
            10,
        );
        assert!(changed);
        assert_eq!(
            f.waiting_message.as_deref(),
            Some("Which auth method should we use?")
        );
        // Notification text lands in the same slot.
        assert!(apply_hook_content(
            &mut f,
            "Notification",
            Some("Claude is waiting for your input".into()),
            None,
            11,
        ));
        assert_eq!(
            f.waiting_message.as_deref(),
            Some("Claude is waiting for your input")
        );
    }

    #[test]
    fn content_stamp_mirrors_actor_fields_onto_the_snapshot() {
        let mut f = test_fused();
        f.current_task = Some("task".into());
        f.waiting_message = Some("ask".into());
        f.last_reply = Some("reply".into());
        f.activity_since = Some(42);
        f.model = Some("Fable 5".into());
        f.context_pct = Some(61.4);
        f.status_ts = Some(43);
        f.agents.insert("a1".into(), 1);
        f.muted = true;
        f.stamp();
        assert_eq!(f.snap.current_task.as_deref(), Some("task"));
        assert_eq!(f.snap.waiting_message.as_deref(), Some("ask"));
        assert_eq!(f.snap.last_reply.as_deref(), Some("reply"));
        assert_eq!(f.snap.activity_since, Some(42));
        assert_eq!(f.snap.model.as_deref(), Some("Fable 5"));
        assert_eq!(f.snap.context_pct, Some(61.4));
        assert_eq!(f.snap.status_ts, Some(43));
        assert_eq!(f.snap.agents, 1);
        assert!(f.snap.muted);
    }
}
