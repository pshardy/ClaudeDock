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

use super::{short_cwd, Activity, FableUsage, RateWindow, SessionSnapshot, UsageState};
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
    /// Takes a list because the repo group's menu mutes every session under one
    /// heading at once, and that has to be one change and one emit — not one per
    /// session, which would flash the panel through intermediate states.
    SetMuted { session_ids: Vec<String>, muted: bool },
    /// User set or cleared a session's plan-review override (right-click → Review
    /// plans here). `None` restores "follow the global setting". Actor-owned and
    /// in-memory, exactly like `muted`. A list, for the same reason as `SetMuted`.
    SetPlanReview { session_ids: Vec<String>, plan_review: Option<bool> },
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
    /// A new reading of the Fable weekly limit, from `refresh::fable`. `None`
    /// means the account has no such limit.
    Fable(Option<FableUsage>),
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
    /// Whether the event was read from the fallback log at startup. Such an
    /// event can be hours old, because the helper also writes there when a pipe
    /// write fails while the dock is running.
    pub replayed: bool,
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
    /// Whether `hook_activity` came from a replayed event (`HookSignal::replayed`).
    hook_replayed: bool,
    /// Whether the session is `Waiting` and no live hook has reported it yet, so
    /// it hasn't toasted. See `toast_due`.
    quiet_waiting: bool,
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
    /// Per-session plan-review override. `None` follows the global setting.
    /// Actor-owned and stamped like `muted`.
    plan_review: Option<bool>,
    /// User name override (right-click → Rename). Actor-owned and stamped like
    /// `muted`; wins over the poll-derived `ai_title`/`name` in the display.
    custom_name: Option<String>,
    /// Last *raw* fused activity (Busy/Idle/Waiting/Unknown, before the latch).
    /// Kept so we can detect the Busy→Idle "turn just finished" edge that arms
    /// the latch below, and the Waiting→other edge that clears it.
    raw_activity: Activity,
    /// The "awaiting your input" latch for IDE-hosted, status-less (VS Code)
    /// sessions. Set when a turn finishes while you're not looking at the IDE
    /// window; surfaces as `Unseen` (and fires the toast). Cleared when you
    /// acknowledge — the IDE window becomes foreground (incl. clicking the row to
    /// focus it) — or when new work starts. Always false for other session kinds.
    awaiting_input: bool,
    /// Background task still running for this session? Fed by the poll snapshot
    /// every cycle and refreshed at the `Stop` hook (closing the gap before the
    /// next poll). `resolve_display` reads it to turn a turn-end into `Background`
    /// instead of `Idle`/`Unseen`, suppressing the "done — your move" toast.
    bg_outstanding: bool,
    /// Whether the main loop's turn is still running, per its own hooks: set by
    /// a main-loop `UserPromptSubmit`, `PreToolUse` or `PostToolUse`, cleared by
    /// `Stop`. `signal_activity` reads it to tell a foreground subagent, which
    /// runs inside the turn, from a background one that outlives it.
    turn_open: bool,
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
        self.snap.plan_review = self.plan_review;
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
/// you're not looking, we want to surface a *transient* `Unseen` ("finished,
/// you haven't looked yet") and raise the toast on that edge. Two independent reasons it can't
/// be a pure map. A VS Code (`claude-vscode`) session writes no `status`, and the
/// extension suppresses Claude's `Notification` hook, so a plain `Stop` is the
/// only "done" signal it gives us. And for CLI/dock sessions the only other
/// "done" signal was Claude Code's idle-prompt `Notification`. It comes about 60
/// seconds late and never clears when you look at the session, so the ipc layer
/// drops it (see `ipc::is_idle_nag`), and this latch is the only prompt "done"
/// signal. The synthesized `Unseen` stays transient: a finished turn
/// you've already seen, or one already done when the app started, must read
/// `Idle`. So we flag it only on the real Busy→Idle edge while the session isn't
/// attended, and clear it the moment you attend it (focus its IDE window, or
/// select its dock terminal in the shown viewport) or new work starts.
///
/// A finished turn needs nothing from you, so the latch shows `Unseen`, not
/// `Waiting`. `Waiting` ("Needs you") is kept for an explicit question
/// (AskUserQuestion/ExitPlanMode, via the `PreToolUse` hook or inference) and a
/// permission `Notification`. Those come from the raw activity, not this latch.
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

    // A `Waiting` that no hook asserted comes from the session file or the
    // transcript. Both report only real asks, but carry no message.
    let has_ask = f.waiting_message.is_some() || f.hook_activity != Some(Activity::Waiting);
    let display = bg_overlay(display, f.bg_outstanding, has_ask);
    if display == Activity::Background {
        // A turn-end with background work outstanding is "still running, you can
        // type", not "needs you" — it must never hold the attention latch.
        f.awaiting_input = false;
    }
    display
}

/// Fold the background-task overlay onto a freshly-resolved display state. A turn
/// that ended while a background task is still running isn't "done — your move",
/// so it must neither toast nor latch: a plain finish (`Idle`), the done-latch
/// `Unseen`, and a `Waiting` with no message all become `Background`. The one
/// `Waiting` that survives is a *real* attention request — a question /
/// permission / plan (`has_ask`, which `resolve_display` works out): you
/// genuinely are needed even mid-background-work, so it stays `Waiting` and
/// notifies. Everything else (`Busy`, `Unknown`, no outstanding task) passes
/// through untouched.
fn bg_overlay(display: Activity, bg_outstanding: bool, has_ask: bool) -> Activity {
    if bg_outstanding
        && (display == Activity::Idle
            || display == Activity::Unseen
            || (display == Activity::Waiting && !has_ask))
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
    } else if *prev_raw == Activity::Waiting && *raw != Activity::Waiting {
        // You just answered a question, which means you looked at the session.
        // Without this, a bare CLI session (never "attended") would go back to
        // Unseen right after you answered a background subagent's question.
        false
    } else if latch && attended {
        // Still flagged, but you've now attended the session — acknowledged.
        false
    } else {
        latch
    };
    // A real ask outranks the latch: a question raised after an unseen finish
    // (a background subagent's, say) must still read "Needs you".
    let display = if new_latch && *raw != Activity::Waiting {
        Activity::Unseen
    } else {
        raw.clone()
    };
    (new_latch, display)
}

/// Fuse a session's poll + hook state into one activity. IDE-hosted sessions
/// (VS Code: a resolved window but no `status`) get the surgical anti-flap rule;
/// CLI/Rider fuse by recency, except that some `status` values only count until
/// the first live hook arrives (see `yields_to_hooks`). A replayed hook can be
/// hours old, so it competes with every `status` by recency.
fn fuse(f: &Fused) -> Activity {
    if let Some(hook) = &f.hook_activity {
        if !f.hook_replayed && yields_to_hooks(f.snap.status_raw.as_deref()) {
            return hook.clone();
        }
    }
    let ide_jsonl = f.snap.ide.is_some() && f.snap.status_raw.is_none();
    fuse_activity(
        &f.poll_activity,
        f.poll_ts,
        f.hook_activity.as_ref(),
        f.hook_ts,
        ide_jsonl,
    )
}

/// Whether a session file's `status` is used only while no live hook has reported
/// the session's activity. That is the case after the dock starts: the hook for an
/// open question went to the previous dock process, so `status` is the only
/// record of it.
///
/// Every value except "busy" and "idle" yields. Hooks are more precise than
/// "waiting" and "shell". For example, "waiting" can remain after a turn ended
/// with background work running, and it would turn that session's `Background`
/// into "Needs you". A session without `status` doesn't yield, because its
/// activity comes from the transcript and has its own rule in `fuse_activity`.
fn yields_to_hooks(status: Option<&str>) -> bool {
    !matches!(status, None | Some("busy" | "idle"))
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
    usage: UsageTracker,
    usage_emitted_ts: i64,
    /// Counts last pushed to the tray lens, to skip redundant icon swaps.
    tray_counts: crate::tray::TrayCounts,
}

/// How long a window stays in the back/forward history after its last session
/// ended. One failed read of a session file makes a live session look ended
/// until the next poll, 2.5 seconds later, and must not remove its window.
const NAV_GRACE_MS: i64 = 4_000;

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
    refresh_registry: crate::refresh::RefreshRegistry,
    fable: crate::refresh::fable::FableProbe,
    shell_pids: crate::term::ShellPids,
) {
    let mut st = ActorState {
        sessions: HashMap::new(),
        pending: HashMap::new(),
        pending_status: HashMap::new(),
        ended: Vec::new(),
        usage: UsageTracker::default(),
        usage_emitted_ts: 0,
        tray_counts: crate::tray::TrayCounts::default(),
    };

    // Two kinds of hidden session are not in `refresh_registry`: refresh sessions
    // started by the other build (release or debug), and the one-second sessions
    // that read the Fable limit (`refresh::fable`). They are recognized by their cwd, a refresh folder,
    // and their ids are remembered here so their hooks and status reports are
    // dropped too. Hooks only update sessions a poll has already admitted, so
    // learning the id from the poll is early enough. The set gains at most one
    // id per refresh press or Fable reading, so it stays small.
    let refresh_roots = crate::refresh::hidden_roots(&app);
    let mut foreign_refresh: HashSet<String> = HashSet::new();

    while let Ok(msg) = rx.recv() {
        match msg {
            // The hidden usage-refresh session (see `crate::refresh`) is dropped
            // from every session-bearing stream so it never shows up in the UI —
            // but NOT from `Usage` below, which is the whole reason it exists (and
            // account usage is global anyway).
            WatcherMsg::Poll(snapshots) => {
                let snapshots =
                    hide_refresh(snapshots, &refresh_registry, &refresh_roots, &mut foreign_refresh);
                apply_poll(&app, &mut st, snapshots, &registry, &shell_pids)
            }
            WatcherMsg::Hook(sig) => {
                if is_refresh(&refresh_registry, &sig.session_id)
                    || foreign_refresh.contains(&sig.session_id)
                {
                    continue;
                }
                apply_hook(&app, &mut st, sig, &registry)
            }
            WatcherMsg::SetMuted { session_ids, muted } => {
                apply_set_muted(&app, &mut st, session_ids, muted, &registry)
            }
            WatcherMsg::SetPlanReview { session_ids, plan_review } => {
                apply_set_plan_review(&app, &mut st, session_ids, plan_review, &registry)
            }
            WatcherMsg::SetName { session_id, custom_name } => {
                apply_set_name(&app, &mut st, session_id, custom_name, &registry)
            }
            WatcherMsg::DismissEnded { session_id } => {
                apply_dismiss_ended(&app, &mut st, session_id, &registry)
            }
            // Usage is account-global — deliberately never filtered by the refresh
            // registry; harvesting it is the point of the hidden session. A report
            // FROM one of those sessions is its proof of life (see `confirm_usage`).
            WatcherMsg::Usage(new) => {
                crate::refresh::confirm_usage(&refresh_registry, new.session_id.as_deref());
                apply_usage(&app, &mut st.usage, &mut st.usage_emitted_ts, new, &usage_registry);
                fable.note_activity();
            }
            WatcherMsg::Fable(reading) => {
                apply_fable(&app, &mut st.usage, reading, &usage_registry)
            }
            WatcherMsg::SessionStatus(stat) => {
                if is_refresh(&refresh_registry, &stat.session_id)
                    || foreign_refresh.contains(&stat.session_id)
                {
                    continue;
                }
                apply_session_status(&app, &mut st, stat, &registry)
            }
        }
    }
    logging::log("watcher actor stopped (all producers dropped)");
}

/// True when `id` is one of the hidden usage-refresh sessions. Those are filtered
/// out of the session map (poll / hook / status) so they never surface in the UI
/// — but never out of `Usage`, which is the whole reason they exist. See
/// `crate::refresh`.
fn is_refresh(reg: &crate::refresh::RefreshRegistry, id: &str) -> bool {
    reg.lock().unwrap_or_else(|p| p.into_inner()).contains_key(id)
}

/// Drop the hidden refresh sessions from a poll batch before the actor tracks
/// them, so they neither appear in the list nor fire notifications. A session
/// is hidden when its id is in `reg` (this build's refresh session), or when its
/// cwd is under one of `roots` (a Fable reading, or the other build). Ids found by cwd are
/// added to `foreign`, so the caller can drop their hooks and status reports.
fn hide_refresh(
    snaps: Vec<SessionSnapshot>,
    reg: &crate::refresh::RefreshRegistry,
    roots: &[String],
    foreign: &mut HashSet<String>,
) -> Vec<SessionSnapshot> {
    let hidden = reg.lock().unwrap_or_else(|p| p.into_inner());
    snaps
        .into_iter()
        .filter(|s| {
            if hidden.contains_key(&s.session_id) {
                return false;
            }
            if crate::refresh::is_hidden_cwd(&s.cwd, roots) {
                foreign.insert(s.session_id.clone());
                return false;
            }
            true
        })
        .collect()
}

/// A proposed window transition (a percentage drop, or a reset boundary that
/// moved *back*) awaiting confirmation, with how many consecutive reports have now
/// corroborated it. A genuine reset is a *sustained* new reading; a stale cached
/// straggler is a *lone* one from the past — so a lone report never reaches the
/// threshold and is never displayed. "Consecutive" is gated on both the reset
/// boundary and the value staying low (`candidate_continues`), so neither an
/// unrelated straggler on a different boundary nor one that springs back toward the
/// old hold can sum into a false confirmation.
#[derive(Debug, Clone)]
struct Candidate {
    window: RateWindow,
    count: u32,
}

/// Consecutive corroborating reports needed to adopt an *ambiguous* transition (a
/// drop the reset boundary didn't clearly justify). Two is the minimum that tells
/// a sustained reset from a one-off straggler. The asymmetry justifies leaning
/// toward adoption: a wrongly-adopted dip self-heals on the very next real reading
/// (it's `>=` the lowered hold, so it's taken as accrual and the true figure
/// returns within a tick), whereas a wrongly-rejected reset stays stuck high for
/// days — the bug this confirmation gate exists to fix.
const RESET_CONFIRMATIONS: u32 = 2;

/// Consecutive reports that must omit a held window before the actor drops it.
///
/// Claude Code puts a window in `rate_limits` only while the API reports it and
/// its `resets_at` has not passed. It replaces its readings wholesale on every API
/// response, so an account that has a window carries it in every fresh report.
/// Some accounts have no 5-hour window at all (for example the Ultra plan), and
/// an account can lose it while the dock runs. Every report then omits it, and
/// without this rule the last reading stayed on screen until the app restarted.
///
/// One omission is not proof, because a session whose own reading has expired
/// also omits the window. That happens when it renders its status line again
/// after more than 5 hours idle, before its next API response. Such a session
/// sends one or two reports, and three consecutive omissions rule it out. If it
/// does clear the window by mistake, the next report that carries the window
/// restores it, so the cost is a brief gap in the row and not a wrong number.
/// A held window whose `resets_at` has already passed is dropped on the first
/// omission instead, because it describes a window that is over.
const ABSENT_CONFIRMATIONS: u32 = 3;

/// Per-window reconcile state that carries between reports: the pending drop
/// candidate (see `merge_window`) and the count of consecutive reports that
/// omitted the window (see `ABSENT_CONFIRMATIONS`).
#[derive(Debug, Clone, Default)]
struct WindowTrack {
    cand: Option<Candidate>,
    absent: u32,
}

/// The held usage value plus the per-window reconcile state. Owned by the actor:
/// `state` is what the panel sees; `five` and `seven` hold the in-flight
/// reset-confirmation and omission counts (see `merge_window` and
/// `track_window`).
#[derive(Default)]
struct UsageTracker {
    state: Option<UsageState>,
    five: WindowTrack,
    seven: WindowTrack,
}

/// Two readings describe the same window when their reset boundaries match. When
/// either side omits the boundary (it's optional in the statusline payload) we
/// can't tell them apart, so we assume the same window and let the percentage
/// invariant do the discriminating.
fn same_window(o: &RateWindow, n: &RateWindow) -> bool {
    match (o.resets_at, n.resets_at) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Whether a new reading corroborates a pending candidate — same proposed window
/// AND a value still in the candidate's low regime. Matching the boundary alone is
/// not enough: a stale straggler can share the (slowly-moving) weekly boundary yet
/// carry a figure that springs back toward the old hold, which is NOT evidence of
/// the same reset. So we also require the reading to stay on the candidate's side
/// of the gap to the held value — at or below their midpoint. A genuine reset
/// rebuilds slowly from the bottom and stays well under the midpoint for many
/// ticks; a straggler near the old hold clears the candidate and restarts the
/// count. Threshold-free: the midpoint scales with the drop, so there's no tuned
/// constant to get wrong (and requiring `<= candidate` instead would wrongly
/// reject the reset's own rebuild, e.g. a 2%→3% step).
fn candidate_continues(c: &Candidate, held: &RateWindow, n: &RateWindow) -> bool {
    same_window(&c.window, n)
        && n.used_percentage <= (c.window.used_percentage + held.used_percentage) / 2.0
}

/// Reconcile one rate-limit window across reports. The account quota only accrues
/// within a window — it falls solely at the `resets_at` boundary — yet a status
/// line carries whatever figure that session had cached, which can lag. So a
/// long-idle session finishing pushes a *lower, older* number that arrives *after*
/// a fresher, higher one and, taken at face value, drags the panel down.
///
/// Three outcomes, in order:
///   1. The reset boundary strictly advanced — a normal scheduled rollover. A
///      report from the past can only carry an equal-or-earlier boundary, so a
///      later one is unambiguous: adopt the drop at once (no confirmation lag).
///   2. Same window, reading non-decreasing — ordinary accrual. Adopt, and clear
///      any pending candidate (a dip it proposed has just recovered, which means
///      that dip *was* a straggler).
///   3. Anything else is an *ambiguous* drop: the percentage fell within the
///      window, or the boundary moved *back*. That's either a genuine off-schedule
///      reset (the plan can be reset ahead of its `resets_at`, leaving the boundary
///      unchanged or re-anchored earlier — both look like a stale figure) or an
///      actual stale straggler, and one report can't tell them apart. Rejecting it
///      outright left an early reset stuck high until usage climbed back past the
///      stale number; accepting it outright brought back the straggler drag-down.
///      So we hold the established reading and remember the drop as a candidate,
///      adopting only once `RESET_CONFIRMATIONS` consecutive reports corroborate
///      it. A lone straggler never gets there; a real reset confirms in ~2 ticks.
///
/// Returns the window to keep, whether `new` supplied it (this feeds the staleness
/// clock, so a held-back report can't pose as a fresh reading), and the candidate
/// to carry into the next report.
fn merge_window(
    old: Option<&RateWindow>,
    cand: Option<&Candidate>,
    new: Option<&RateWindow>,
) -> (Option<RateWindow>, bool, Option<Candidate>) {
    match (old, new) {
        (None, None) => (None, false, None),
        (None, Some(n)) => (Some(n.clone()), true, None),
        // A report silent on this window keeps the value and any pending
        // candidate. `track_window` handles this case before calling here, and it
        // drops the window once enough reports omit it.
        (Some(o), None) => (Some(o.clone()), false, cand.cloned()),
        (Some(o), Some(n)) => {
            // 1. Scheduled rollover: boundary strictly forward → trust it at once.
            if let (Some(a), Some(b)) = (o.resets_at, n.resets_at) {
                if b > a {
                    return (Some(n.clone()), true, None);
                }
            }
            // 2. Accrual in the established window: usage is monotonic, so an
            // at-or-above reading is real. Recovering past the hold also retires a
            // candidate the previous (straggler) dip had opened.
            if same_window(o, n) && n.used_percentage >= o.used_percentage {
                return (Some(n.clone()), true, None);
            }
            // 3. Ambiguous drop — confirm before adopting (see the doc comment).
            // Corroboration needs the same boundary AND a value still in the low
            // regime (`candidate_continues`), so a straggler sharing the boundary
            // can't pose as the second vote.
            let next = match cand {
                Some(c) if candidate_continues(c, o, n) => Candidate {
                    window: n.clone(),
                    count: c.count + 1,
                },
                _ => Candidate { window: n.clone(), count: 1 },
            };
            if next.count >= RESET_CONFIRMATIONS {
                (Some(n.clone()), true, None)
            } else {
                (Some(o.clone()), false, Some(next))
            }
        }
    }
}

/// Reconcile one window like `merge_window`, and also drop a held window that
/// reports keep omitting (see `ABSENT_CONFIRMATIONS`). `now_ms` is the report's
/// epoch-ms timestamp, used to tell whether the held window has already reset.
/// Returns the window to keep, whether this report changed it, and the state to
/// carry into the next report. Dropping the window counts as a change, so the
/// strip's "as of" time advances with it.
fn track_window(
    old: Option<&RateWindow>,
    track: &WindowTrack,
    new: Option<&RateWindow>,
    now_ms: i64,
) -> (Option<RateWindow>, bool, WindowTrack) {
    if let (Some(o), None) = (old, new) {
        let absent = track.absent + 1;
        let expired = o.resets_at.is_some_and(|r| r.saturating_mul(1000) <= now_ms);
        if expired || absent >= ABSENT_CONFIRMATIONS {
            return (None, true, WindowTrack::default());
        }
        return (
            Some(o.clone()),
            false,
            WindowTrack { cand: track.cand.clone(), absent },
        );
    }
    let (kept, fresh, cand) = merge_window(old, track.cand.as_ref(), new);
    (kept, fresh, WindowTrack { cand, absent: 0 })
}

/// Pure core of `apply_usage`: fold `new` onto the held `prev` and its per-window
/// reconcile state, keeping, confirming or dropping each window via
/// `track_window`, and holding the prior "as of" when `new` adds nothing fresh.
/// Returns the reconciled state and the per-window state for the next report.
fn reconcile_usage(
    prev: Option<&UsageState>,
    five: &WindowTrack,
    seven: &WindowTrack,
    new: &UsageState,
) -> (UsageState, WindowTrack, WindowTrack) {
    let (five_hour, fresh_five, five) = track_window(
        prev.and_then(|u| u.five_hour.as_ref()),
        five,
        new.five_hour.as_ref(),
        new.ts,
    );
    let (seven_day, fresh_seven, seven) = track_window(
        prev.and_then(|u| u.seven_day.as_ref()),
        seven,
        new.seven_day.as_ref(),
        new.ts,
    );
    // A report counts as "adopted" when it contributed a reading to either
    // window (or is the first one). Only then do the timestamp and reporting
    // session advance; a wholly-held-back report leaves them where they were so
    // the strip dims rather than claiming the held number is current.
    let adopted = fresh_five || fresh_seven || prev.is_none();
    let state = UsageState {
        five_hour,
        seven_day,
        // Status-line reports never carry it, so keep the last one.
        fable: prev.and_then(|u| u.fable.clone()),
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
    };
    (state, five, seven)
}

/// Fold in one usage report. Rather than overwrite (freshest *arrival* isn't the
/// freshest *reading* — see `merge_window`), reconcile against the last value.
/// The registry mirror gets the reconciled value (so `get_usage` seeds with the
/// trusted number, not a stale-low one); the frontend event fires when the
/// readings changed — or on the heartbeat, so a long busy stretch with static
/// percentages still refreshes the panel's staleness clock.
fn apply_usage<R: Runtime>(
    app: &AppHandle<R>,
    tracker: &mut UsageTracker,
    emitted_ts: &mut i64,
    new: UsageState,
    registry: &UsageRegistry,
) {
    let (merged, five, seven) =
        reconcile_usage(tracker.state.as_ref(), &tracker.five, &tracker.seven, &new);
    let changed = tracker
        .state
        .as_ref()
        .is_none_or(|old| !old.same_readings(&merged));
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
    tracker.state = Some(merged);
    tracker.five = five;
    tracker.seven = seven;
}

/// Replace the Fable reading and tell the panel. It needs no reconciling,
/// because one worker takes the readings in order, and no session's cached figure
/// is involved. A reading that arrives before the first status-line report
/// is dropped, because the panel shows no usage strip yet, and that first report
/// requests a new reading.
fn apply_fable<R: Runtime>(
    app: &AppHandle<R>,
    tracker: &mut UsageTracker,
    reading: Option<FableUsage>,
    registry: &UsageRegistry,
) {
    let Some(state) = tracker.state.as_mut() else { return };
    let window = |r: &Option<FableUsage>| r.as_ref().map(|f| f.window.clone());
    if window(&state.fable) != window(&reading) {
        logging::log(&format!("USAGE   fable={}", fmt_window(&window(&reading))));
    }
    state.fable = reading;
    *registry.lock().unwrap_or_else(|p| p.into_inner()) = Some(state.clone());
    let _ = app.emit("usage-update", &*state);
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
                // `None` means this poll didn't read the transcript, so keep
                // the value the `Stop` hook or an earlier poll set.
                if let Some(bg) = poll_bg {
                    f.bg_outstanding = bg;
                }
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
                    maybe_notify(app, f, &before, &after, None);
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
                    plan_review: None,
                    poll_activity,
                    poll_ts,
                    hook_activity: None,
                    hook_ts: None,
                    hook_replayed: false,
                    quiet_waiting: false,
                    ide,
                    dock_terminal_id,
                    muted: false,
                    custom_name: None,
                    // A session discovered already-finished must NOT flag Unseen
                    // (the "old loaded session" case): starting from Unknown means
                    // there's no Busy→Idle edge here, so the latch stays clear.
                    raw_activity: Activity::Unknown,
                    awaiting_input: false,
                    bg_outstanding: poll_bg.unwrap_or(false),
                    turn_open: false,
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
                        if let Some(act) = signal_activity(&mut f.turn_open, &sig) {
                            f.hook_activity = Some(act);
                            f.hook_ts = Some(sig.ts);
                            f.hook_replayed = sig.replayed;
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
                // A new session can ask before the poll finds it. Its live hook
                // is then already folded in and still toasts. A state known only
                // from files or replayed hooks, as after the dock starts, doesn't.
                let live = f.hook_activity.clone().filter(|_| !f.hook_replayed);
                let after = f.snap.activity.clone();
                maybe_notify(app, &mut f, &Activity::Unknown, &after, live.as_ref());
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

/// The activity a hook signal asserts for its session, if any, and the update
/// to the session's `turn_open` flag. Main-loop events are mapped by
/// `Activity::from_hook` and open or close the turn.
///
/// Tool events from inside a subagent depend on whether the main turn is open:
/// - Open: the subagent is a foreground one, so its work asserts `Busy` as the
///   main loop's would. This also moves the session out of `Waiting` once you
///   answer a subagent's question.
/// - Closed: the subagent is a background agent that outlived the turn. Its
///   work asserts nothing, because `Busy` would hide the turn end and the row
///   would read "Working" until the agent finished. The one exception is the
///   `PostToolUse` of a blocking tool: you just answered its question, so it
///   asserts `Idle`, which `bg_overlay` then shows as `Background`.
///
/// In both cases a subagent's blocking tool (a question) asserts `Waiting`.
fn signal_activity(turn_open: &mut bool, sig: &HookSignal) -> Option<Activity> {
    let activity = Activity::from_hook(&sig.event, sig.tool_name.as_deref());
    if sig.agent_id.is_none() {
        match sig.event.as_str() {
            "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => *turn_open = true,
            "Stop" => *turn_open = false,
            _ => {}
        }
        return activity;
    }
    if *turn_open || activity == Some(Activity::Waiting) {
        return activity;
    }
    let answered = sig.event == "PostToolUse"
        && sig.tool_name.as_deref().is_some_and(|t| crate::watcher::BLOCKING_TOOLS.contains(&t));
    answered.then_some(Activity::Idle)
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
    // Only `SessionStart` (and unknown events) carry none of these. The
    // activity itself is decided below, because it depends on the session.
    if Activity::from_hook(&sig.event, sig.tool_name.as_deref()).is_none()
        && sig.detail.is_none()
        && sig.agent_id.is_none()
    {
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
            let activity = signal_activity(&mut f.turn_open, &sig);
            let mut changed =
                apply_hook_content(f, &sig.event, sig.detail, sig.agent_id, sig.ts);
            let before = f.snap.activity.clone();
            let mut after = before.clone();
            let live = activity.clone().filter(|_| !sig.replayed);
            if let Some(activity) = activity {
                f.hook_activity = Some(activity);
                f.hook_ts = Some(sig.ts);
                f.hook_replayed = sig.replayed;
                after = resolve_display(app, f);
            }
            if before != after {
                f.activity_since = Some(sig.ts);
            }
            f.stamp();
            f.snap.activity = after.clone();
            if before != after {
                log_change(f, &before, &after, "hook");
                changed = true;
            }
            // Also runs without a change: the poll may have shown the question
            // before its hook arrived.
            if before != after || live.is_some() {
                maybe_notify(app, f, &before, &after, live.as_ref());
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

/// Set or clear the plan-review override on each of `session_ids`. `None`
/// restores "follow the global setting". Same actor-owned, re-emit-on-change
/// shape as `apply_set_muted`. One emit covers the whole list, so a repo group's
/// menu changes every row it names in a single frame.
fn apply_set_plan_review<R: Runtime>(
    app: &AppHandle<R>,
    st: &mut ActorState,
    session_ids: Vec<String>,
    plan_review: Option<bool>,
    registry: &SessionRegistry,
) {
    let mut changed = false;
    for session_id in session_ids {
        match st.sessions.get_mut(&session_id) {
            Some(f) if f.plan_review != plan_review => {
                f.plan_review = plan_review;
                f.snap.plan_review = plan_review;
                logging::log(&format!(
                    "PLANREV session={session_id} override={plan_review:?} ({})",
                    short_cwd(&f.snap.cwd)
                ));
                changed = true;
            }
            Some(_) => {}
            None => logging::log(&format!(
                "PLANREV session={session_id} override={plan_review:?} (no such session)"
            )),
        }
    }
    if changed {
        emit(app, st, registry);
    }
}

/// Set the mute flag on each of `session_ids` (Phase 4). Mute is forward-
/// looking: it never recalls a toast already shown, only suppresses future ones
/// (the dispatcher reads `snap.muted`). Re-emits once, so the panel reflects the
/// whole change at once. Sessions that are gone, or already in the requested
/// state, are skipped.
fn apply_set_muted<R: Runtime>(
    app: &AppHandle<R>,
    st: &mut ActorState,
    session_ids: Vec<String>,
    muted: bool,
    registry: &SessionRegistry,
) {
    let mut changed = false;
    for session_id in session_ids {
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

/// Whether a display change from `before` to `after` should ask the dispatcher
/// for a toast. Entering `Waiting` from any other state counts, including from
/// `Unseen`: a question asked after an unseen finish needs its own toast,
/// because the "finished" toast did not say the session needs you, and with
/// Settings set to "needs you" only there was no "finished" toast at all.
/// Entering `Unseen` counts only from a state that toasts neither way, so a
/// return from `Waiting` to `Unseen` stays quiet. The dispatcher's per-episode
/// dedupe (`claim_episode`) still limits each turn to one toast of each kind.
fn is_notify_edge(before: &Activity, after: &Activity) -> bool {
    match after {
        Activity::Waiting => *before != Activity::Waiting,
        Activity::Unseen => !matches!(before, Activity::Waiting | Activity::Unseen),
        _ => false,
    }
}

/// Whether to ask the dispatcher for a toast. Only a live hook can cause one.
/// `live` is the activity that hook asserted, or `None` when the change came from
/// a poll or a replayed hook. Without this rule, starting the dock would toast
/// every question that was already open.
///
/// The poll can show `Waiting` just before the hook for the same question
/// arrives. `quiet` remembers that no toast was raised for it, so the hook still
/// raises one although the display doesn't change.
fn toast_due(quiet: &mut bool, before: &Activity, after: &Activity, live: Option<&Activity>) -> bool {
    let due = match live {
        Some(Activity::Waiting) if *quiet => *after == Activity::Waiting,
        Some(_) => is_notify_edge(before, after),
        None => false,
    };
    if due || *after != Activity::Waiting {
        *quiet = false;
    } else if *before != Activity::Waiting {
        *quiet = true;
    }
    due
}

/// Fire a notification when a live hook makes a session *enter* `Waiting` or
/// `Unseen` (see `toast_due` and `is_notify_edge`), and close its notify episode
/// when it resumes work. `Waiting` toasts because you are needed, `Unseen`
/// because a turn finished while you weren't looking. Centralized so every
/// transition site shares one rule.
/// Entering Busy resets the per-episode toast dedupe so the *next* turn-end
/// toasts again — without it, the dispatcher would only ever toast a session
/// once for its whole lifetime.
fn maybe_notify<R: Runtime>(
    app: &AppHandle<R>,
    f: &mut Fused,
    before: &Activity,
    after: &Activity,
    live: Option<&Activity>,
) {
    if toast_due(&mut f.quiet_waiting, before, after, live) {
        crate::notify::dispatcher::on_waiting(app, &f.snap);
    } else if *after == Activity::Busy {
        crate::notify::dispatcher::on_active(&f.snap.session_id);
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
    // The windows that stay in the back/forward history: those with a live
    // session, or one that ended less than NAV_GRACE_MS ago.
    let now = now_ms();
    let windows: Vec<(isize, u32)> = list
        .iter()
        .filter(|s| s.ended_at.is_none_or(|t| now.saturating_sub(t) < NAV_GRACE_MS))
        .filter_map(|s| s.ide.as_ref().map(|i| (i.hwnd, i.pid)))
        .collect();
    *registry.lock().unwrap_or_else(|p| p.into_inner()) = list;
    crate::remote::server::sessions_changed(app);
    crate::nav::retain(app, |e| match e {
        crate::nav::NavEntry::Window { hwnd, pid } => windows.contains(&(*hwnd, *pid)),
        crate::nav::NavEntry::Terminal { .. } => true,
    });

    // Tray lens: amber while any session needs you (`Waiting`), green while any
    // is working, slate otherwise, for insight with the panel closed. A finished
    // turn you haven't seen (`Unseen`) needs nothing from you, so it toasts but
    // leaves the lens slate. Only touch the tray when the counts change. Hidden
    // SDK/agent sessions are excluded so the lens matches what the panel shows.
    let hide_sdk = crate::settings::read(app).hide_sdk_sessions;
    let counts = crate::tray::TrayCounts::from_activities(
        st.sessions
            .values()
            .filter(|f| !(hide_sdk && f.snap.host == "SDK"))
            .map(|f| &f.snap.activity)
            // Sessions on other PCs count too, while those PCs are connected.
            .chain(&crate::remote::client::activities(app, hide_sdk)),
    );
    if counts != st.tray_counts {
        st.tray_counts = counts;
        crate::tray::set_status(app, counts);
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
        // Busy→Idle via the Stop hook while you're NOT looking → Unseen (toast
        // edge). Same for any latching host: VS Code, CLI, dock.
        assert_eq!(update_latch(&Busy, &Idle, true, false, true, false), (true, Unseen));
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
        // Latched Unseen, still idle, but now the IDE is foreground → acknowledged.
        assert_eq!(update_latch(&Idle, &Idle, true, true, false, true), (false, Idle));
        // Until then it persists across idle cycles.
        assert_eq!(update_latch(&Idle, &Idle, true, false, false, true), (true, Unseen));
    }

    #[test]
    fn only_live_hooks_toast() {
        use Activity::*;
        let mut quiet = false;
        // Found waiting at startup: no toast, on this poll or later ones.
        assert!(!toast_due(&mut quiet, &Unknown, &Waiting, None));
        assert!(!toast_due(&mut quiet, &Waiting, &Waiting, None));
        // Answering it doesn't toast, and the next question does, once.
        assert!(!toast_due(&mut quiet, &Waiting, &Busy, Some(&Busy)));
        assert!(toast_due(&mut quiet, &Busy, &Waiting, Some(&Waiting)));
        assert!(!toast_due(&mut quiet, &Waiting, &Waiting, Some(&Waiting)));
        // The poll shows a question first, then its hook arrives.
        assert!(!toast_due(&mut quiet, &Waiting, &Busy, Some(&Busy)));
        assert!(!toast_due(&mut quiet, &Busy, &Waiting, None));
        assert!(toast_due(&mut quiet, &Waiting, &Waiting, Some(&Waiting)));
        assert!(!toast_due(&mut quiet, &Waiting, &Waiting, Some(&Waiting)));
        // A finished turn toasts from its hook only.
        assert!(toast_due(&mut quiet, &Busy, &Unseen, Some(&Idle)));
        assert!(!toast_due(&mut quiet, &Busy, &Unseen, None));
    }

    #[test]
    fn notify_edges() {
        use Activity::*;
        // Entering either toasting state from a quiet one is an edge.
        assert!(is_notify_edge(&Busy, &Waiting));
        assert!(is_notify_edge(&Idle, &Unseen));
        assert!(is_notify_edge(&Background, &Unseen));
        // A question after an unseen finish is an edge of its own.
        assert!(is_notify_edge(&Unseen, &Waiting));
        // Staying put, or falling back from Waiting to Unseen, is not.
        assert!(!is_notify_edge(&Waiting, &Waiting));
        assert!(!is_notify_edge(&Unseen, &Unseen));
        assert!(!is_notify_edge(&Waiting, &Unseen));
        assert!(!is_notify_edge(&Waiting, &Idle));
        assert!(!is_notify_edge(&Busy, &Idle));
    }

    #[test]
    fn latch_never_hides_a_real_ask() {
        use Activity::*;
        // A question raised while the latch is set (a background subagent asks
        // after an unseen finish) reads Waiting, not Unseen.
        assert_eq!(update_latch(&Idle, &Waiting, true, false, false, true), (true, Waiting));
        // Attending it clears the latch but the question still needs you.
        assert_eq!(update_latch(&Waiting, &Waiting, true, true, false, true), (false, Waiting));
    }

    #[test]
    fn answering_a_question_clears_the_latch() {
        use Activity::*;
        // Unseen, then a question (latch still set), then you answer it while
        // the turn is closed: the session reads Idle, not Unseen again.
        assert_eq!(update_latch(&Waiting, &Idle, true, false, false, true), (false, Idle));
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
        assert_eq!(bg_overlay(Unseen, false, false), Unseen);
        assert_eq!(bg_overlay(Busy, false, false), Busy);

        // Outstanding task: a plain finish, the done-latch Unseen, and a Waiting
        // with no real ask all fold into Background — no toast, no latch.
        assert_eq!(bg_overlay(Idle, true, false), Background);
        assert_eq!(bg_overlay(Unseen, true, false), Background);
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
            fable: None,
            ts,
            session_id: None,
        }
    }

    /// Per-window reconcile state with no candidate and no omissions yet.
    fn untracked() -> WindowTrack {
        WindowTrack::default()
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
        let (out, _, _) = reconcile_usage(Some(&held), &untracked(), &untracked(), &stale);
        assert_eq!(out.five_hour.unwrap().used_percentage, 60.0);
        assert_eq!(out.seven_day.unwrap().used_percentage, 40.0);
        // Nothing fresh adopted → the "as of" clock holds, so the strip can dim.
        assert_eq!(out.ts, 1_000);
    }

    #[test]
    fn reconcile_accepts_a_higher_reading_and_advances_the_clock() {
        let held = usage(Some((60.0, Some(100))), Some((40.0, Some(200))), 1_000);
        let higher = usage(Some((63.0, Some(100))), Some((40.0, Some(200))), 5_000);
        let (out, _, _) = reconcile_usage(Some(&held), &untracked(), &untracked(), &higher);
        assert_eq!(out.five_hour.unwrap().used_percentage, 63.0);
        assert_eq!(out.ts, 5_000, "a real update advances the staleness clock");
    }

    #[test]
    fn reconcile_accepts_the_drop_when_the_window_rolls_over() {
        // New reset instant (200 > 100) ⇒ the window reset; the low number is real.
        let held = usage(Some((95.0, Some(100))), None, 1_000);
        let rolled = usage(Some((2.0, Some(200))), None, 5_000);
        let (out, _, _) = reconcile_usage(Some(&held), &untracked(), &untracked(), &rolled);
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
        let (out, _, _) = reconcile_usage(Some(&held), &untracked(), &untracked(), &partial);
        assert_eq!(out.five_hour.unwrap().used_percentage, 61.0);
        assert_eq!(out.seven_day.unwrap().used_percentage, 40.0);
    }

    #[test]
    fn reconcile_keeps_the_fable_reading() {
        let mut held = usage(None, Some((40.0, Some(200))), 1_000);
        held.fable = Some(FableUsage { window: rw(5.0, Some(200)), ts: 900 });
        let next = usage(None, Some((41.0, Some(200))), 5_000);
        let (out, _, _) = reconcile_usage(Some(&held), &untracked(), &untracked(), &next);
        assert_eq!(out.fable, held.fable);
    }

    #[test]
    fn reconcile_takes_the_first_report_wholesale() {
        let first = usage(Some((12.0, Some(100))), Some((8.0, Some(200))), 5_000);
        let (out, _, _) = reconcile_usage(None, &untracked(), &untracked(), &first);
        assert_eq!(out.five_hour.unwrap().used_percentage, 12.0);
        assert_eq!(out.ts, 5_000);
    }

    // merge_window(old, cand, new) -> (kept, fresh, next_candidate). The
    // confirmation gate: an ambiguous drop is held until corroborated.
    fn rw(pct: f64, resets_at: Option<i64>) -> RateWindow {
        RateWindow { used_percentage: pct, resets_at }
    }

    #[test]
    fn merge_window_accepts_a_scheduled_rollover_immediately() {
        // Boundary strictly forward (200 > 100): unambiguous, no confirmation lag,
        // and it supersedes any pending candidate.
        let stale_cand = Candidate { window: rw(60.0, Some(100)), count: 1 };
        let (kept, fresh, next) =
            merge_window(Some(&rw(95.0, Some(100))), Some(&stale_cand), Some(&rw(2.0, Some(200))));
        assert_eq!(kept.unwrap().used_percentage, 2.0);
        assert!(fresh);
        assert!(next.is_none(), "a rollover clears the pending candidate");
    }

    #[test]
    fn merge_window_holds_a_lone_straggler_then_recovers_without_dipping() {
        // The original drag-down bug: one stale-low report (50 < held 60, same
        // boundary) must not be displayed — it's held back and remembered.
        let (kept, fresh, cand) =
            merge_window(Some(&rw(60.0, Some(100))), None, Some(&rw(50.0, Some(100))));
        assert_eq!(kept.unwrap().used_percentage, 60.0, "the dip is suppressed");
        assert!(!fresh, "a held-back report can't pose as fresh");
        let cand = cand.expect("the dip is remembered as a candidate");
        assert_eq!(cand.count, 1);
        // The next real reading recovers past the hold → accrual wins, candidate
        // retired, the strip never dipped.
        let (kept, fresh, next) =
            merge_window(Some(&rw(60.0, Some(100))), Some(&cand), Some(&rw(61.0, Some(100))));
        assert_eq!(kept.unwrap().used_percentage, 61.0);
        assert!(fresh);
        assert!(next.is_none());
    }

    #[test]
    fn merge_window_confirms_an_off_schedule_reset_after_two_low_reports() {
        // THE user's weekly bug: the plan is reset ahead of schedule, so usage
        // drops (30 -> 2) but the reset boundary is unchanged. The first low report
        // is held (could be a straggler); the second corroborating one confirms the
        // reset and the strip finally drops — instead of staying stuck at 30 until
        // usage climbs back past it.
        let (kept, fresh, cand) =
            merge_window(Some(&rw(30.0, Some(100))), None, Some(&rw(2.0, Some(100))));
        assert_eq!(kept.unwrap().used_percentage, 30.0, "report 1: held pending");
        assert!(!fresh);
        let (kept, fresh, next) = merge_window(
            Some(&rw(30.0, Some(100))),
            cand.as_ref(),
            Some(&rw(3.0, Some(100))),
        );
        assert_eq!(kept.unwrap().used_percentage, 3.0, "report 2: reset confirmed");
        assert!(fresh);
        assert!(next.is_none());
    }

    #[test]
    fn merge_window_confirms_a_reset_reanchored_to_an_earlier_boundary() {
        // An off-schedule reset can also move the boundary *back* (100 < held 200).
        // The old code rejected that as a pre-rollover straggler and stuck; now two
        // consecutive reports on the new earlier boundary confirm it.
        let (kept, _, cand) =
            merge_window(Some(&rw(30.0, Some(200))), None, Some(&rw(5.0, Some(100))));
        assert_eq!(kept.unwrap().used_percentage, 30.0, "report 1: held pending");
        let (kept, fresh, next) = merge_window(
            Some(&rw(30.0, Some(200))),
            cand.as_ref(),
            Some(&rw(6.0, Some(100))),
        );
        let kept = kept.unwrap();
        assert_eq!(kept.used_percentage, 6.0);
        assert_eq!(kept.resets_at, Some(100), "the new boundary is adopted with the value");
        assert!(fresh);
        assert!(next.is_none());
    }

    #[test]
    fn merge_window_rejects_a_same_boundary_straggler_as_false_confirmation() {
        // An off-schedule reset (30 -> 2, boundary unchanged) is pending. Before a
        // real corroborating reading arrives, a stale straggler from the OLD regime
        // (25, same boundary) springs back toward the hold — it must NOT count as
        // the second vote (the boundary matches but the value doesn't), so it
        // restarts the count instead of adopting a wrong 25.
        let (kept, _, cand) =
            merge_window(Some(&rw(30.0, Some(100))), None, Some(&rw(2.0, Some(100))));
        assert_eq!(kept.unwrap().used_percentage, 30.0);
        let (kept, fresh, cand2) = merge_window(
            Some(&rw(30.0, Some(100))),
            cand.as_ref(),
            Some(&rw(25.0, Some(100))), // near the old hold → not in the low regime
        );
        assert_eq!(kept.unwrap().used_percentage, 30.0, "straggler must not confirm");
        assert!(!fresh);
        let cand2 = cand2.expect("count restarts on the straggler");
        assert_eq!(cand2.count, 1, "not bumped to the adoption threshold");
        assert_eq!(cand2.window.used_percentage, 25.0);
        // A genuine low reading (the reset rebuilding from the bottom) does confirm,
        // even though it's *above* the prior candidate — the midpoint rule admits
        // the rebuild that a bare `<= candidate` check would wrongly reject.
        let (kept, fresh, next) = merge_window(
            Some(&rw(30.0, Some(100))),
            Some(&cand2),
            Some(&rw(3.0, Some(100))),
        );
        assert_eq!(kept.unwrap().used_percentage, 3.0, "real low confirms the reset");
        assert!(fresh);
        assert!(next.is_none());
    }

    #[test]
    fn merge_window_without_a_boundary_confirms_a_rollover_in_two_reports() {
        // When resets_at is absent (the statusline payload may omit it), step 1's
        // immediate-adopt fast path can't fire, so even a real rollover is treated
        // as an ambiguous drop and needs corroboration. Real payloads carry
        // resets_at, so this is the degraded fallback — pinned here so the extra
        // confirmation latency is intentional, not an accident.
        let (kept, fresh, cand) =
            merge_window(Some(&rw(95.0, None)), None, Some(&rw(2.0, None)));
        assert_eq!(kept.unwrap().used_percentage, 95.0, "first low report is held");
        assert!(!fresh);
        let (kept, fresh, _) =
            merge_window(Some(&rw(95.0, None)), cand.as_ref(), Some(&rw(3.0, None)));
        assert_eq!(kept.unwrap().used_percentage, 3.0, "confirmed on the second");
        assert!(fresh);
    }

    #[test]
    fn merge_window_does_not_confirm_two_unrelated_stragglers() {
        // Two low reports that disagree on their boundary aren't a sustained reset —
        // they're separate stragglers. The count must restart, not sum, so the hold
        // survives until genuinely consistent reports arrive.
        let (_, _, cand) =
            merge_window(Some(&rw(70.0, Some(100))), None, Some(&rw(30.0, Some(100))));
        let (kept, fresh, next) = merge_window(
            Some(&rw(70.0, Some(100))),
            cand.as_ref(),
            Some(&rw(68.0, Some(50))), // different (older) boundary → not a continuation
        );
        assert_eq!(kept.unwrap().used_percentage, 70.0, "still held");
        assert!(!fresh);
        assert_eq!(next.expect("restarted candidate").count, 1);
    }

    #[test]
    fn reconcile_confirms_a_weekly_reset_across_two_reports() {
        // End-to-end through reconcile_usage: the weekly drops off-schedule while
        // the 5h keeps accruing. Report 1 holds the weekly; report 2 confirms it.
        let held = usage(Some((40.0, Some(100))), Some((30.0, Some(200))), 1_000);
        let r1 = usage(Some((41.0, Some(100))), Some((2.0, Some(200))), 2_000);
        let (out1, fc, sc) = reconcile_usage(Some(&held), &untracked(), &untracked(), &r1);
        assert_eq!(out1.five_hour.as_ref().unwrap().used_percentage, 41.0, "5h accrues");
        assert_eq!(out1.seven_day.as_ref().unwrap().used_percentage, 30.0, "weekly held");
        let r2 = usage(Some((42.0, Some(100))), Some((3.0, Some(200))), 3_000);
        let (out2, _, _) = reconcile_usage(Some(&out1), &fc, &sc, &r2);
        assert_eq!(out2.seven_day.unwrap().used_percentage, 3.0, "weekly reset confirmed");
        assert_eq!(out2.ts, 3_000);
    }

    /// Feeds `reports` through `reconcile_usage` from `held`, carrying the
    /// per-window state, and returns the reconciled state after each report.
    fn reconcile_all(held: UsageState, reports: &[UsageState]) -> Vec<UsageState> {
        let (mut state, mut five, mut seven) = (held, untracked(), untracked());
        let mut out = Vec::new();
        for r in reports {
            let (s, f, w) = reconcile_usage(Some(&state), &five, &seven, r);
            (state, five, seven) = (s.clone(), f, w);
            out.push(s);
        }
        out
    }

    #[test]
    fn reconcile_drops_a_window_the_account_stopped_reporting() {
        // The account lost its 5-hour window while the dock ran (the Ultra plan
        // has none). The held 5h reading has not reset yet, and every later
        // report carries only the weekly window.
        let held = usage(Some((2.0, Some(10_000))), Some((30.0, Some(20_000))), 1_000);
        let weekly_only: Vec<_> = (2..=4)
            .map(|i| usage(None, Some((31.0, Some(20_000))), i * 1_000))
            .collect();
        let out = reconcile_all(held, &weekly_only);
        assert!(out[0].five_hour.is_some(), "one omission is not proof");
        assert!(out[1].five_hour.is_some(), "two omissions are not proof");
        assert!(out[2].five_hour.is_none(), "the third omission drops the 5h window");
        assert_eq!(out[2].seven_day.as_ref().unwrap().used_percentage, 31.0);
        assert_eq!(out[2].ts, 4_000);
    }

    #[test]
    fn reconcile_drops_an_expired_window_on_the_first_omission() {
        // The held 5h window reset at epoch 1 s; the report at 5 s omits it.
        let held = usage(Some((40.0, Some(1))), Some((30.0, Some(20_000))), 500);
        let out = reconcile_all(held, &[usage(None, Some((30.0, Some(20_000))), 5_000)]);
        assert!(out[0].five_hour.is_none());
        assert_eq!(out[0].ts, 5_000, "dropping the window is a fresh change");
    }

    #[test]
    fn reconcile_keeps_a_window_when_a_report_between_omissions_carries_it() {
        // A 5h account: a session idle past its own 5h reset omits the window,
        // an active session reports it in between, and the count restarts.
        let held = usage(Some((10.0, Some(10_000))), Some((30.0, Some(20_000))), 1_000);
        let omit = |ts| usage(None, Some((30.0, Some(20_000))), ts);
        let carry = |ts| usage(Some((11.0, Some(10_000))), Some((30.0, Some(20_000))), ts);
        let reports = [omit(2_000), omit(3_000), carry(4_000), omit(5_000), omit(6_000)];
        let out = reconcile_all(held, &reports);
        assert!(out.iter().all(|s| s.five_hour.is_some()));
        assert_eq!(out[4].five_hour.as_ref().unwrap().used_percentage, 11.0);
    }

    #[test]
    fn reconcile_restores_a_dropped_window_on_its_next_report() {
        let held = usage(None, Some((30.0, Some(20_000))), 1_000);
        let back = usage(Some((0.0, Some(10_000))), Some((30.0, Some(20_000))), 2_000);
        let out = reconcile_all(held, &[back]);
        assert_eq!(out[0].five_hour.as_ref().unwrap().used_percentage, 0.0);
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

    /// Subagent tool events follow the main turn: inside it they count as
    /// work, after `Stop` they assert nothing, and a question from a subagent
    /// always asks the user.
    #[test]
    fn signal_activity_follows_the_main_turn_for_subagents() {
        use Activity::*;
        let sig = |event: &str, tool: Option<&str>, agent: Option<&str>| HookSignal {
            session_id: "s".into(),
            event: event.into(),
            ts: 1,
            tool_name: tool.map(Into::into),
            detail: None,
            agent_id: agent.map(Into::into),
            bg_outstanding: None,
            replayed: false,
        };
        let mut open = false;
        // The main loop opens the turn; a foreground subagent's work is Busy.
        assert_eq!(signal_activity(&mut open, &sig("UserPromptSubmit", None, None)), Some(Busy));
        assert!(open);
        assert_eq!(signal_activity(&mut open, &sig("PreToolUse", Some("Bash"), Some("a1"))), Some(Busy));
        // Answering a foreground subagent's question resumes work.
        assert_eq!(
            signal_activity(&mut open, &sig("PostToolUse", Some("AskUserQuestion"), Some("a1"))),
            Some(Busy)
        );
        // After Stop, a background agent's work asserts nothing...
        assert_eq!(signal_activity(&mut open, &sig("Stop", None, None)), Some(Idle));
        assert!(!open);
        assert_eq!(signal_activity(&mut open, &sig("PreToolUse", Some("Bash"), Some("a1"))), None);
        assert_eq!(signal_activity(&mut open, &sig("PostToolUse", Some("Bash"), Some("a1"))), None);
        // ...but its question asks the user, and the answer ends the wait.
        assert_eq!(
            signal_activity(&mut open, &sig("PreToolUse", Some("AskUserQuestion"), Some("a1"))),
            Some(Waiting)
        );
        assert_eq!(
            signal_activity(&mut open, &sig("PostToolUse", Some("AskUserQuestion"), Some("a1"))),
            Some(Idle)
        );
        assert!(!open, "subagent events never open the main turn");
    }

    /// A question asked before the dock started has no hook, so the session
    /// file's "waiting" shows it. Once a hook arrives, the hook decides, even
    /// though the file's timestamp is newer.
    #[test]
    fn waiting_status_counts_only_until_the_first_live_hook() {
        let mut f = test_fused();
        f.snap.status_raw = Some("waiting".into());
        f.poll_activity = Activity::Waiting;
        f.poll_ts = Some(200);
        assert_eq!(fuse(&f), Activity::Waiting);
        f.hook_activity = Some(Activity::Idle);
        f.hook_ts = Some(100);
        assert_eq!(fuse(&f), Activity::Idle);
        // A replayed hook wins only when it is newer than the file.
        f.hook_replayed = true;
        assert_eq!(fuse(&f), Activity::Waiting);
        f.hook_ts = Some(300);
        assert_eq!(fuse(&f), Activity::Idle);
        f.hook_ts = Some(100);
        f.hook_replayed = false;
        // "busy" and "idle" still compete by recency.
        f.snap.status_raw = Some("busy".into());
        f.poll_activity = Activity::Busy;
        assert_eq!(fuse(&f), Activity::Busy);
    }

    // apply_hook_content: the per-session content rules.
    fn test_fused() -> Fused {
        Fused {
            plan_review: None,
            snap: SessionSnapshot {
                plan_review: None,
                pid: 1,
                session_id: "s".into(),
                cwd: "C:\\x\\y".into(),
                repo_root: None,
                project: None,
                worktree: None,
                host: "CLI".into(),
                name: None,
                ai_title: None,
                custom_name: None,
                activity: Activity::Unknown,
                status_raw: None,
                bg_outstanding: None,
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
            hook_replayed: false,
            quiet_waiting: false,
            ide: None,
            dock_terminal_id: None,
            muted: false,
            custom_name: None,
            raw_activity: Activity::Unknown,
            awaiting_input: false,
            bg_outstanding: false,
            turn_open: false,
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

    // The hidden usage-refresh session (crate::refresh) must be invisible: dropped
    // from the poll/hook/status streams by id, but — crucially — its account usage
    // still flows (the `Usage` arm never calls `is_refresh`; that's the point).
    #[test]
    fn refresh_sessions_are_hidden_from_the_list() {
        let reg = crate::refresh::new_refresh_registry();
        reg.lock().unwrap().insert("refresh-id".to_string(), 0);

        // is_refresh flags exactly the registered id.
        assert!(is_refresh(&reg, "refresh-id"));
        assert!(!is_refresh(&reg, "real-session"));

        // hide_refresh removes the refresh session, keeps a real one.
        let mut refresh_snap = test_fused().snap;
        refresh_snap.session_id = "refresh-id".into();
        let mut real_snap = test_fused().snap;
        real_snap.session_id = "real-session".into();
        let mut foreign = HashSet::new();
        let out = hide_refresh(vec![refresh_snap, real_snap], &reg, &[], &mut foreign);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].session_id, "real-session");
        // A registered id is not "foreign": hooks for it are dropped via `reg`.
        assert!(foreign.is_empty());
    }

    #[test]
    fn hide_refresh_drops_the_other_builds_refresh_session_by_cwd() {
        // The other build started this session, so `reg` does not know its id.
        let reg = crate::refresh::new_refresh_registry();
        let roots = vec![r"c:\appdata\com.claudedock.dev\refresh-devbuild".to_string()];
        let mut other = test_fused().snap;
        other.session_id = "other-build-refresh".into();
        other.cwd = r"C:\AppData\com.claudedock.dev\refresh-devbuild".into();
        let mut real = test_fused().snap;
        real.session_id = "real".into();
        real.cwd = r"C:\Projects\ClaudeDock".into();
        let mut foreign = HashSet::new();
        let out = hide_refresh(vec![other, real], &reg, &roots, &mut foreign);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].session_id, "real");
        // Remembered, so the actor also drops this session's hooks and status.
        assert!(foreign.contains("other-build-refresh"));
    }

    #[test]
    fn hide_refresh_is_a_noop_with_an_empty_registry() {
        // No refresh session spawned yet (the common case) → nothing is filtered.
        let reg = crate::refresh::new_refresh_registry();
        let mut s = test_fused().snap;
        s.session_id = "real".into();
        let out = hide_refresh(vec![s], &reg, &[], &mut HashSet::new());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].session_id, "real");
    }
}
