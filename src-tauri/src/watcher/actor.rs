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
use tauri::{AppHandle, Emitter, Runtime};

pub type WatcherTx = std::sync::mpsc::Sender<WatcherMsg>;

/// For IDE-hosted (VS Code) sessions, how long a `Busy` hook stays authoritative
/// over a conflicting transcript `Idle`. Hooks fire on every prompt / tool /
/// turn-end, so a gap longer than this means the session has genuinely gone quiet
/// (or hooks were lost) and the transcript is the better guess by then.
const HOOK_STALE_MS: i64 = 90_000;

/// Messages into the actor.
pub enum WatcherMsg {
    /// One poll cycle's worth of sessions whose process is confirmed alive.
    Poll(Vec<SessionSnapshot>),
    /// One hook event, distilled to what fusion needs.
    Hook(HookSignal),
    /// User toggled notification muting for a session (Phase 4). Routed through
    /// the actor so it stays the single writer of the session map.
    SetMuted { session_id: String, muted: bool },
    /// An account-usage report parsed from a status-line (`Status`) event.
    /// Account-global, not per-session — the actor keeps one, newest wins.
    Usage(UsageState),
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
    /// User mute flag (Phase 4). Like `ide`, this is actor-owned state stamped
    /// onto each refreshed snapshot so a poll cycle can't clobber it.
    muted: bool,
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
}

/// A hook that arrived before the poll loop discovered its session. Held until
/// the session shows up in a poll cycle, then folded in. (Only hooks that assert
/// an activity are worth stashing.)
struct PendingHook {
    activity: Activity,
    ts: i64,
}

/// Recompute a session's displayed activity, maintaining the VS Code
/// "awaiting your input" latch. Mutates `f.raw_activity` and `f.awaiting_input`.
///
/// Why a latch instead of a pure map: a VS Code (`claude-vscode`) session writes
/// no `status`, and the extension owns its prompt UX so it suppresses Claude's
/// `Notification` hook (verified from live hook history) — the signal that means
/// "blocked on you, raise the toast." VS Code *does* fire the lifecycle/activity
/// hooks (UserPromptSubmit/Pre+PostToolUse/Stop) so Busy/Idle is now push-driven,
/// but with `Notification` missing a plain turn-end (`Stop`) is indistinguishable
/// from "finished, awaiting you." So we synthesize that `Waiting`: it must be
/// *transient* ("needs you now"), not a permanent label — a finished turn you've
/// already seen, or one already done when the app started, should read `Idle`. We
/// flag it only on the real Busy→Idle edge while the IDE window isn't foreground,
/// and clear it once you look at that window (which also covers clicking the row
/// to focus it). (An explicit question — AskUserQuestion/ExitPlanMode — is a
/// *real* `Waiting` via the `PreToolUse` hook or inference, not this latch.)
fn resolve_display(f: &mut Fused) -> Activity {
    let raw = fuse(f);
    let prev_raw = std::mem::replace(&mut f.raw_activity, raw.clone());

    // Only IDE-hosted, status-less sessions (VS Code) use the latch. CLI/Rider
    // (have `status` + a real Notification hook) and Desktop/SDK (no focusable
    // window) display the raw activity unchanged.
    let ide_jsonl = f.snap.ide.is_some() && f.snap.status_raw.is_none();
    let foreground = ide_jsonl
        && f.snap
            .ide
            .as_ref()
            .map(|w| crate::win::is_foreground(w.hwnd))
            .unwrap_or(false);

    // The latch may only arm on a *hook*-sourced Idle (the Stop hook): a
    // transcript-inferred Idle is too noisy to trust as "the turn finished".
    let idle_from_hook = matches!(f.hook_activity, Some(Activity::Idle));
    let (latch, display) = update_latch(
        &prev_raw,
        &raw,
        ide_jsonl,
        foreground,
        idle_from_hook,
        f.awaiting_input,
    );
    f.awaiting_input = latch;
    display
}

/// Pure latch transition — the testable core of `resolve_display`. Returns the
/// new latch value and the activity to display. `idle_from_hook` is true only
/// when the current Idle came from the Stop hook; the latch arms on the Busy→Idle
/// edge only then, since a transcript-inferred Idle can be a mid-turn pause.
fn update_latch(
    prev_raw: &Activity,
    raw: &Activity,
    ide_jsonl: bool,
    foreground: bool,
    idle_from_hook: bool,
    latch: bool,
) -> (bool, Activity) {
    if !ide_jsonl {
        return (false, raw.clone());
    }
    let new_latch = if *raw == Activity::Busy {
        // Working (or you just responded) — nothing is pending.
        false
    } else if *raw == Activity::Idle && *prev_raw == Activity::Busy && idle_from_hook {
        // Turn just finished *per the Stop hook* (the reliable turn-end signal):
        // flag for attention unless you're already looking.
        !foreground
    } else if latch && foreground {
        // Still flagged, but you've now looked at the window — acknowledged.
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

/// Run the actor loop. Returns only when every sender has dropped (app shutdown).
pub fn run<R: Runtime>(
    app: AppHandle<R>,
    rx: Receiver<WatcherMsg>,
    registry: SessionRegistry,
    usage_registry: UsageRegistry,
) {
    let mut sessions: HashMap<String, Fused> = HashMap::new();
    let mut pending: HashMap<String, PendingHook> = HashMap::new();
    let mut usage: Option<UsageState> = None;
    let mut usage_emitted_ts: i64 = 0;

    while let Ok(msg) = rx.recv() {
        match msg {
            WatcherMsg::Poll(snapshots) => {
                apply_poll(&app, &mut sessions, &mut pending, snapshots, &registry)
            }
            WatcherMsg::Hook(sig) => apply_hook(&app, &mut sessions, &mut pending, sig, &registry),
            WatcherMsg::SetMuted { session_id, muted } => {
                apply_set_muted(&app, &mut sessions, session_id, muted, &registry)
            }
            WatcherMsg::Usage(new) => {
                apply_usage(&app, &mut usage, &mut usage_emitted_ts, new, &usage_registry)
            }
        }
    }
    logging::log("watcher actor stopped (all producers dropped)");
}

/// Fold in one usage report. The registry mirror always gets the newest report
/// (so `get_usage` seeds with a fresh timestamp), but the frontend event only
/// fires when the readings changed — or on the heartbeat, so a long busy stretch
/// with static percentages still refreshes the panel's staleness clock.
fn apply_usage<R: Runtime>(
    app: &AppHandle<R>,
    last: &mut Option<UsageState>,
    emitted_ts: &mut i64,
    new: UsageState,
    registry: &UsageRegistry,
) {
    let changed = last.as_ref().is_none_or(|old| !old.same_readings(&new));
    *registry.lock().unwrap_or_else(|p| p.into_inner()) = Some(new.clone());
    if changed {
        logging::log(&format!(
            "USAGE   5h={} wk={} (session={})",
            fmt_window(&new.five_hour),
            fmt_window(&new.seven_day),
            new.session_id.as_deref().unwrap_or("?"),
        ));
    }
    if changed || new.ts.saturating_sub(*emitted_ts) >= USAGE_HEARTBEAT_MS {
        let _ = app.emit("usage-update", &new);
        *emitted_ts = new.ts;
    }
    *last = Some(new);
}

fn fmt_window(w: &Option<RateWindow>) -> String {
    match w {
        Some(w) => format!("{:.1}%", w.used_percentage),
        None => "-".into(),
    }
}

/// Apply one poll cycle. Poll is the membership authority: any session not in
/// this set has ended (process dead or file gone) and is dropped.
fn apply_poll<R: Runtime>(
    app: &AppHandle<R>,
    sessions: &mut HashMap<String, Fused>,
    pending: &mut HashMap<String, PendingHook>,
    snapshots: Vec<SessionSnapshot>,
    registry: &SessionRegistry,
) {
    let mut seen: HashSet<String> = HashSet::new();

    for snap in snapshots {
        let id = snap.session_id.clone();
        seen.insert(id.clone());
        let poll_activity = snap.activity.clone();
        let poll_ts = snap.updated_at;

        match sessions.get_mut(&id) {
            Some(f) => {
                let before = f.snap.activity.clone();
                f.snap = snap; // refresh all poll-derived fields
                f.snap.ide = f.ide.clone(); // re-stamp the cached IDE window
                f.snap.muted = f.muted; // re-stamp the actor-owned mute flag
                f.poll_activity = poll_activity;
                f.poll_ts = poll_ts;
                let after = resolve_display(f);
                f.snap.activity = after.clone();
                if before != after {
                    log_change(f, &before, &after, "poll");
                    maybe_notify(app, &before, &after, &f.snap);
                }
            }
            None => {
                // Resolve the hosting IDE window once, here at discovery. Pass
                // the cwd so IDEs that host multiple project windows in one
                // process (Rider) resolve to *this* session's window.
                let ide = crate::win::resolve_ide_window(snap.pid, &snap.cwd);
                let mut f = Fused {
                    snap,
                    poll_activity,
                    poll_ts,
                    hook_activity: None,
                    hook_ts: None,
                    ide: ide.clone(),
                    muted: false,
                    // A session discovered already-finished must NOT flag Waiting
                    // (the "old loaded session" case): starting from Unknown means
                    // there's no Busy→Idle edge here, so the latch stays clear.
                    raw_activity: Activity::Unknown,
                    awaiting_input: false,
                };
                f.snap.ide = ide;
                // Fold in a hook that beat us to discovery.
                if let Some(p) = pending.remove(&id) {
                    f.hook_activity = Some(p.activity);
                    f.hook_ts = Some(p.ts);
                }
                f.snap.activity = resolve_display(&mut f);
                log_started(&f);
                log_resolve(&f);
                // A session discovered already Waiting (an adopted pending hook)
                // is a fresh edge into Waiting from nothing.
                maybe_notify(app, &Activity::Unknown, &f.snap.activity.clone(), &f.snap);
                sessions.insert(id, f);
            }
        }
    }

    let gone: Vec<String> = sessions
        .keys()
        .filter(|k| !seen.contains(*k))
        .cloned()
        .collect();
    for id in gone {
        if let Some(f) = sessions.remove(&id) {
            log_ended(&f, &id);
        }
    }

    emit(app, sessions, registry);
}

/// Apply one hook event. May flip activity immediately (no poll wait) and emit.
fn apply_hook<R: Runtime>(
    app: &AppHandle<R>,
    sessions: &mut HashMap<String, Fused>,
    pending: &mut HashMap<String, PendingHook>,
    sig: HookSignal,
    registry: &SessionRegistry,
) {
    // SessionEnd: the session is wrapping up. Membership stays poll-driven (the
    // process can briefly outlive the hook), so we only clear the hook overlay
    // and let poll-absence log the ENDED. Also drop any unclaimed pending hook.
    if sig.event == "SessionEnd" {
        pending.remove(&sig.session_id);
        let mut changed = false;
        if let Some(f) = sessions.get_mut(&sig.session_id) {
            let before = f.snap.activity.clone();
            f.hook_activity = None;
            f.hook_ts = None;
            let after = resolve_display(f);
            f.snap.activity = after.clone();
            if before != after {
                log_change(f, &before, &after, "hook");
                changed = true;
            }
        }
        if changed {
            emit(app, sessions, registry);
        }
        return;
    }

    // SessionStart asserts no activity (discovery only); the activity-bearing
    // events (Notification/Stop/UserPromptSubmit/Pre+PostToolUse) map via from_hook.
    let Some(activity) = Activity::from_hook(&sig.event, sig.tool_name.as_deref()) else {
        return;
    };

    let mut changed = false;
    match sessions.get_mut(&sig.session_id) {
        Some(f) => {
            let before = f.snap.activity.clone();
            f.hook_activity = Some(activity);
            f.hook_ts = Some(sig.ts);
            let after = resolve_display(f);
            f.snap.activity = after.clone();
            if before != after {
                log_change(f, &before, &after, "hook");
                maybe_notify(app, &before, &after, &f.snap);
                changed = true;
            }
        }
        None => {
            // Hook beat poll discovery — stash it for the poll loop to fold in.
            pending.insert(
                sig.session_id.clone(),
                PendingHook {
                    activity,
                    ts: sig.ts,
                },
            );
        }
    }
    if changed {
        emit(app, sessions, registry);
    }
}

/// Toggle a session's mute flag (Phase 4). Mute is forward-looking: it never
/// recalls a toast already shown, only suppresses future ones (the dispatcher
/// reads `snap.muted`). Re-emits so the panel reflects the new flag at once.
/// No-ops if the session is gone or already in the requested state.
fn apply_set_muted<R: Runtime>(
    app: &AppHandle<R>,
    sessions: &mut HashMap<String, Fused>,
    session_id: String,
    muted: bool,
    registry: &SessionRegistry,
) {
    let mut changed = false;
    match sessions.get_mut(&session_id) {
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
        emit(app, sessions, registry);
    }
}

/// Fire a notification when a session *enters* the Waiting state (the edge, not
/// the level). Centralized so every transition site shares one rule.
fn maybe_notify<R: Runtime>(
    app: &AppHandle<R>,
    before: &Activity,
    after: &Activity,
    snap: &SessionSnapshot,
) {
    if *after == Activity::Waiting && *before != Activity::Waiting {
        crate::notify::dispatcher::on_waiting(app, snap);
    }
}

fn emit<R: Runtime>(
    app: &AppHandle<R>,
    sessions: &HashMap<String, Fused>,
    registry: &SessionRegistry,
) {
    // One owned list serves both consumers: the frontend event and the shared
    // registry that commands resolve sessions from. The clone is cheap (a few
    // entries per ~2.5s cycle).
    let list: Vec<SessionSnapshot> = sessions.values().map(|f| f.snap.clone()).collect();
    let _ = app.emit("sessions-update", &list);
    *registry.lock().unwrap_or_else(|p| p.into_inner()) = list;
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

    // The VS Code latch: update_latch(prev_raw, raw, ide_jsonl, foreground,
    // idle_from_hook, latch).
    #[test]
    fn latch_non_ide_sessions_display_raw_unchanged() {
        use Activity::*;
        // CLI/Rider/Desktop (ide_jsonl=false): never latched, raw passes through.
        assert_eq!(update_latch(&Busy, &Idle, false, false, false, false), (false, Idle));
        assert_eq!(update_latch(&Busy, &Idle, false, false, false, true), (false, Idle));
    }

    #[test]
    fn latch_arms_on_finish_edge_when_not_foreground() {
        use Activity::*;
        // Busy→Idle via the Stop hook while you're NOT looking → Waiting (toast edge).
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
}
