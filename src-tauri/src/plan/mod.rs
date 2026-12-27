// Plan review: hold a session's `ExitPlanMode` call open while the user reads
// the plan in a real window, then answer it for them.
//
// The flow, end to end:
//
//   1. Claude Code is about to ask "approve plan?". Its `PermissionRequest` hook
//      runs claude-dock-hook.exe, which writes the whole plan to our pipe and
//      then blocks, waiting for a verdict.
//   2. ipc::named_pipe hands the request here. We register it, show the `plan`
//      window, and hand back a `oneshot::Receiver` the pipe handler parks on.
//   3. The window renders the markdown. The user clicks. `decide()` fires the
//      oneshot, the pipe handler writes the verdict, and the helper prints it as
//      the hook's stdout. Claude Code never shows its own prompt.
//
// The user can also ignore us and answer in the terminal. That is `Passthrough`:
// the helper prints nothing, Claude Code shows its normal prompt, and the entry
// sticks around in a "waiting for the terminal" state until a later hook event
// (`PostToolUse`, `Stop`, `SessionEnd`) tells us the plan was decided.
//
// A plan has no deadline here. It stays on screen, and its session stays blocked,
// until the user answers it. The card also comes down when the helper goes away
// first, for example because the user pressed Esc in the terminal; the pipe
// handler watches for that (`ipc::named_pipe::verdict_or_hangup`).
//
// Every path must end in a verdict. A plan that is registered and never answered
// leaves a helper, and therefore a Claude Code session, blocked until Claude
// Code's hook timeout (`hooks::timeout_for`). `clear_session`, `dismiss`, and the
// Drop-time sweep in `decide` all exist to make sure the oneshot always fires.
//
// State ownership follows the rest of the app: Rust owns the map, every mutation
// emits the whole payload as `plan-update`, and the frontend never merges.

use crate::logging;
use crate::settings::{SettingsStore, PLAN_REVIEW_ALL, PLAN_REVIEW_OFF};
use crate::state::SessionRegistry;
use crate::watcher::short_cwd;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::sync::oneshot;

pub use crate::ipc::event_schema::Verdict;

/// The window label. Declared in tauri.conf.json, shown/hidden, never created.
pub const WINDOW_LABEL: &str = "plan";

/// One plan waiting on the user, as the frontend sees it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanInfo {
    /// Claude Code's id for the `ExitPlanMode` call. Our primary key: unique
    /// per plan, and stable across the hook events that later clear it.
    pub tool_use_id: String,
    pub session_id: String,
    /// The session's display name from the registry, when we know it.
    pub session_name: Option<String>,
    pub cwd: Option<String>,
    /// `cwd` shortened for a header line.
    pub short_cwd: Option<String>,
    /// First markdown heading in the plan, for the window title.
    pub title: String,
    /// The plan itself. Full markdown, straight from `tool_input.plan`.
    pub plan_md: String,
    pub received_at: i64,
    /// True once the user has chosen to answer in the terminal instead. The
    /// window keeps showing the plan, with the buttons swapped for a note.
    pub answered_elsewhere: bool,
}

struct Pending {
    info: PlanInfo,
    /// Taken when a verdict is sent. `None` means the helper has already been
    /// answered and only the display entry remains.
    verdict: Option<oneshot::Sender<Verdict>>,
}

#[derive(Default)]
struct PlanState {
    pending: HashMap<String, Pending>,
    /// Insertion order, oldest first. The window shows the last one by default.
    order: Vec<String>,
}

/// What the frontend gets on `plan-update` and from `plan_get`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanPayload {
    /// Oldest first, matching `order`.
    pub plans: Vec<PlanInfo>,
}

#[derive(Default)]
pub struct PlanManager {
    inner: Mutex<PlanState>,
}

impl PlanManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PlanState> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn payload_locked(st: &PlanState) -> PlanPayload {
        PlanPayload {
            plans: st
                .order
                .iter()
                .filter_map(|id| st.pending.get(id))
                .map(|p| p.info.clone())
                .collect(),
        }
    }

    pub fn payload(&self) -> PlanPayload {
        Self::payload_locked(&self.lock())
    }

    /// Register a plan and return the receiver the pipe handler parks on.
    ///
    /// A re-registration of the same `tool_use_id` (Claude Code retried, or a
    /// duplicate arrived) passes the previous helper through rather than
    /// leaving it blocked forever.
    pub fn register<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        info: PlanInfo,
    ) -> oneshot::Receiver<Verdict> {
        let (tx, rx) = oneshot::channel();
        let id = info.tool_use_id.clone();
        {
            let mut st = self.lock();
            if let Some(old) = st.pending.remove(&id) {
                if let Some(sender) = old.verdict {
                    let _ = sender.send(Verdict::Passthrough);
                }
                st.order.retain(|x| x != &id);
            }
            st.order.push(id.clone());
            st.pending.insert(
                id.clone(),
                Pending {
                    info,
                    verdict: Some(tx),
                },
            );
        }
        logging::log(&format!("PLAN registered {id}"));
        self.emit(app);
        show_window(app);
        rx
    }

    /// Answer one plan. `Passthrough` keeps the entry on screen (the user is
    /// going to answer in the terminal); anything else removes it.
    pub fn decide<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        tool_use_id: &str,
        verdict: Verdict,
    ) -> Result<(), String> {
        let label = verdict_label(&verdict);
        let hide = {
            let mut st = self.lock();
            {
                let entry = st
                    .pending
                    .get_mut(tool_use_id)
                    .ok_or_else(|| "That plan is no longer waiting for an answer.".to_string())?;
                if let Some(sender) = entry.verdict.take() {
                    let _ = sender.send(verdict.clone());
                }
                entry.info.answered_elsewhere = true;
            }
            if !matches!(verdict, Verdict::Passthrough) {
                st.pending.remove(tool_use_id);
                st.order.retain(|x| x != tool_use_id);
            }
            st.pending.is_empty()
        };
        logging::log(&format!("PLAN decided {tool_use_id} -> {label}"));
        self.emit(app);
        if hide {
            hide_window(app);
        }
        Ok(())
    }

    /// Drop one plan without answering the user's question for them: the helper
    /// is passed through, so Claude Code asks in the terminal instead.
    pub fn dismiss<R: Runtime>(&self, app: &AppHandle<R>, tool_use_id: &str) {
        let hide = {
            let mut st = self.lock();
            if let Some(p) = st.pending.remove(tool_use_id) {
                if let Some(sender) = p.verdict {
                    let _ = sender.send(Verdict::Passthrough);
                }
            }
            st.order.retain(|x| x != tool_use_id);
            st.pending.is_empty()
        };
        logging::log(&format!("PLAN dismissed {tool_use_id}"));
        self.emit(app);
        if hide {
            hide_window(app);
        }
    }

    /// Pass through and forget every plan for a session. Called when a later
    /// hook event proves the plan was already decided somewhere else — the
    /// rejection path in particular produces no `PostToolUse`, so `Stop` is
    /// what closes the window there.
    pub fn clear_session<R: Runtime>(&self, app: &AppHandle<R>, session_id: &str) {
        let (removed, hide) = {
            let mut st = self.lock();
            let ids: Vec<String> = st
                .pending
                .iter()
                .filter(|(_, p)| p.info.session_id == session_id)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &ids {
                if let Some(p) = st.pending.remove(id) {
                    if let Some(sender) = p.verdict {
                        let _ = sender.send(Verdict::Passthrough);
                    }
                }
                st.order.retain(|x| x != id);
            }
            (ids.len(), st.pending.is_empty())
        };
        if removed > 0 {
            logging::log(&format!(
                "PLAN cleared {removed} plan(s) for session {session_id}"
            ));
            self.emit(app);
            if hide {
                hide_window(app);
            }
        }
    }

    /// Pass through everything still waiting. Used when the window is closed:
    /// closing must never leave a session blocked.
    pub fn passthrough_all<R: Runtime>(&self, app: &AppHandle<R>) {
        let count = {
            let mut st = self.lock();
            let n = st.pending.len();
            for (_, p) in st.pending.drain() {
                if let Some(sender) = p.verdict {
                    let _ = sender.send(Verdict::Passthrough);
                }
            }
            st.order.clear();
            n
        };
        if count > 0 {
            logging::log(&format!("PLAN window closed with {count} plan(s) pending"));
            self.emit(app);
        }
    }

    fn emit<R: Runtime>(&self, app: &AppHandle<R>) {
        let _ = app.emit("plan-update", self.payload());
    }
}

fn verdict_label(v: &Verdict) -> &'static str {
    match v {
        Verdict::Allow { .. } => "allow",
        Verdict::Deny { .. } => "deny",
        Verdict::Passthrough => "passthrough",
    }
}

/// The verdict the Accept button sends. It approves the plan and switches the
/// session to auto mode with a `setMode` permission update.
///
/// Without the update, `ExitPlanMode` restores the mode the session had before
/// it entered plan mode. Shift+Tab reaches plan mode through accept-edits, so
/// that was usually accept-edits.
///
/// Claude Code 2.1.303 applies a hook's `setMode` as a plain assignment of the
/// mode field, and `ExitPlanMode` then skips its own mode change because the
/// session is no longer in plan mode. So three steps that the terminal's "Yes,
/// and use auto mode" answer performs do not happen here:
///   - the auto-mode active flag is not set,
///   - allow rules that would let a command skip the auto-mode classifier, such
///     as `Bash(python -c *)`, are not set aside,
///   - the one-time "you have exited plan mode" reminder to the model is not
///     queued. The `ExitPlanMode` tool result still says the plan was approved.
///
/// The main permission check tests the mode itself, so a tool call that no
/// allow rule matches still goes to the classifier. This was read out of the
/// binary, as with the stdout shape in claude-dock-hook.rs. "Answer in the
/// terminal" is the way to get Claude Code's complete auto-mode transition.
pub fn accept_verdict() -> Verdict {
    Verdict::Allow {
        updated_permissions: vec![serde_json::json!({
            "type": "setMode",
            "mode": "auto",
            "destination": "session",
        })],
    }
}

fn show_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window(WINDOW_LABEL) {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn hide_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window(WINDOW_LABEL) {
        let _ = w.hide();
    }
}

/// Build a `PlanInfo` from a `PermissionRequest` hook payload, or `None` if this
/// is not a plan we should intercept.
///
/// Declines in three cases, each of which must fall through to the terminal:
///   - a different tool (the matcher should prevent it; belt and braces),
///   - a subagent's plan (`agent_id` present) — not the user's to approve,
///   - no plan text, which would give the window nothing to render.
pub fn plan_info_from_payload<R: Runtime>(
    app: &AppHandle<R>,
    payload: &serde_json::Value,
    session_id: Option<&str>,
    ts: i64,
) -> Option<PlanInfo> {
    if payload.get("tool_name").and_then(|v| v.as_str()) != Some("ExitPlanMode") {
        return None;
    }
    if payload.get("agent_id").and_then(|v| v.as_str()).is_some() {
        return None;
    }
    let plan_md = payload
        .pointer("/tool_input/plan")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())?
        .to_string();

    let session_id = payload
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| session_id.map(|s| s.to_string()))?;

    // `tool_use_id` is the natural key. Fall back to the session id so a payload
    // that omits it still gets one entry rather than none.
    let tool_use_id = payload
        .get("tool_use_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("session:{session_id}"));

    let cwd = payload
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let session_name = session_display_name(app, &session_id);

    Some(PlanInfo {
        title: plan_title(&plan_md),
        short_cwd: cwd.as_deref().map(short_cwd),
        tool_use_id,
        session_id,
        session_name,
        cwd,
        plan_md,
        received_at: ts,
        answered_elsewhere: false,
    })
}

/// Should this session's plan open the plan window, or be answered where it was
/// asked? Per-session override first, then the global scope.
///
/// The default scope is `dock`, and the reason is about whose screen the prompt
/// belongs on. A session hosted by VS Code or a bare Windows Terminal already
/// has a UI its user is looking at. Taking that prompt over from here would move
/// the decision somewhere they are not looking, and the plan window carries no
/// hint of which terminal it came from. Terminals the dock started are different:
/// the dock is already that session's window manager.
///
/// An unknown session (not in the registry yet) is treated as out of scope
/// unless the scope is `all`. Plans arrive late in a session — the model has to
/// research and write one first — so by then the 2.5s poll has long since found
/// it. Guessing "in scope" here would mean intercepting prompts for sessions we
/// know nothing about.
pub fn should_review<R: Runtime>(app: &AppHandle<R>, session_id: &str) -> ReviewDecision {
    let scope = app
        .try_state::<SettingsStore>()
        .and_then(|s| s.read().ok().map(|g| g.plan_review_scope.clone()))
        .unwrap_or_else(|| crate::settings::PLAN_REVIEW_DOCK.to_string());

    let session = app.try_state::<SessionRegistry>().and_then(|reg| {
        let list = crate::state::read_registry(&reg);
        list.iter()
            .find(|s| s.session_id == session_id)
            .map(|s| (s.plan_review, s.dock_terminal_id.clone()))
    });
    // The user works with this terminal from another PC and can't see a window
    // here, so the plan is answered in the terminal, whatever else is set.
    if let Some((_, Some(terminal))) = &session {
        if crate::remote::server::is_shown_elsewhere(app, terminal) {
            return ReviewDecision::No("shown on another PC");
        }
    }

    decide_review(&scope, session.map(|(own, terminal)| (own, terminal.is_some())))
}

/// The rule itself, with no app state in the way. `session` is `None` when the
/// registry has never seen this session id.
pub fn decide_review(scope: &str, session: Option<(Option<bool>, bool)>) -> ReviewDecision {
    match session {
        // An explicit per-session override beats the global scope, both ways.
        Some((Some(true), _)) => ReviewDecision::Yes,
        Some((Some(false), _)) => {
            ReviewDecision::No("this session is set to answer in its terminal")
        }
        Some((None, is_dock)) => match scope {
            PLAN_REVIEW_ALL => ReviewDecision::Yes,
            PLAN_REVIEW_OFF => ReviewDecision::No("plan review is switched off"),
            _ if is_dock => ReviewDecision::Yes,
            _ => ReviewDecision::No("not a terminal Claude Dock manages"),
        },
        None if scope == PLAN_REVIEW_ALL => ReviewDecision::Yes,
        None => ReviewDecision::No("session not known to the dock yet"),
    }
}

/// Why a plan was or was not taken over, so the log says which rule decided.
#[derive(Debug)]
pub enum ReviewDecision {
    Yes,
    No(&'static str),
}

impl ReviewDecision {
    pub fn is_yes(&self) -> bool {
        matches!(self, ReviewDecision::Yes)
    }
}

/// The session's display name from the registry mirror, preferring the user's
/// own override. Same precedence the session list uses: custom name, then the
/// conversation's auto title, then whatever Claude Code recorded.
fn session_display_name<R: Runtime>(app: &AppHandle<R>, session_id: &str) -> Option<String> {
    let reg = app.try_state::<SessionRegistry>()?;
    let list = crate::state::read_registry(&reg);
    let s = list.iter().find(|s| s.session_id == session_id)?;
    s.custom_name
        .clone()
        .or_else(|| s.ai_title.clone())
        .or_else(|| s.name.clone())
}

/// The plan's first markdown heading, for the window title and the dock row.
/// Falls back to the first non-empty line, then to a fixed label.
pub fn plan_title(md: &str) -> String {
    let heading = md
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with('#'))
        .map(|l| l.trim_start_matches('#').trim());
    let first = md.lines().map(str::trim).find(|l| !l.is_empty());
    let picked = heading.or(first).unwrap_or("Plan ready for review");
    let picked = picked.trim();
    if picked.is_empty() {
        return "Plan ready for review".to_string();
    }
    // Bound it — a plan whose first line is a paragraph should not become a
    // 400-character window title.
    let mut out: String = picked.chars().take(120).collect();
    if picked.chars().count() > 120 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scope rule, which decides whether another program's terminal gets
    /// its prompt taken over. `SessionRow.tsx` reimplements this for the menu
    /// label — keep the two in step.
    #[test]
    fn scope_rule_decides_who_shows_a_plan() {
        use super::decide_review as d;
        const DOCK: &str = crate::settings::PLAN_REVIEW_DOCK;
        const ALL: &str = crate::settings::PLAN_REVIEW_ALL;
        const OFF: &str = crate::settings::PLAN_REVIEW_OFF;

        // Default scope: dock terminals yes, anything else no.
        assert!(d(DOCK, Some((None, true))).is_yes());
        assert!(!d(DOCK, Some((None, false))).is_yes());

        // "all" takes every session; "off" takes none, dock included.
        assert!(d(ALL, Some((None, false))).is_yes());
        assert!(!d(OFF, Some((None, true))).is_yes());

        // A per-session override beats the scope in both directions.
        assert!(d(DOCK, Some((Some(true), false))).is_yes());
        assert!(!d(DOCK, Some((Some(false), true))).is_yes());
        assert!(!d(ALL, Some((Some(false), true))).is_yes());
        assert!(d(OFF, Some((Some(true), false))).is_yes());

        // Unknown session: only "all" claims it. Guessing "yes" under the dock
        // default would intercept prompts for sessions we know nothing about.
        assert!(!d(DOCK, None).is_yes());
        assert!(!d(OFF, None).is_yes());
        assert!(d(ALL, None).is_yes());
    }

    #[test]
    fn title_prefers_the_first_heading() {
        assert_eq!(plan_title("# Rename the thing\n\nbody"), "Rename the thing");
        assert_eq!(plan_title("intro line\n## Later heading"), "Later heading");
    }

    #[test]
    fn title_falls_back_and_stays_bounded() {
        assert_eq!(plan_title(""), "Plan ready for review");
        assert_eq!(plan_title("   \n  \n"), "Plan ready for review");
        assert_eq!(plan_title("just a line"), "just a line");
        let long = format!("# {}", "x".repeat(300));
        let t = plan_title(&long);
        assert_eq!(t.chars().count(), 121, "120 chars plus the ellipsis");
        assert!(t.ends_with('…'));
    }

    /// The helper is a separate binary that parses these replies by hand (it is
    /// deliberately not linked against this lib). These assertions are the
    /// contract between the two: they name the exact keys
    /// `claude-dock-hook.rs::decision_stdout` and `serve_plan_decision` read.
    /// Change one side without the other and a plan decision silently becomes a
    /// passthrough — the session would fall back to the terminal prompt with no
    /// error anywhere. Keep these in step.
    #[test]
    fn replies_carry_the_keys_the_helper_reads() {
        use crate::ipc::event_schema::Reply;

        let ack = serde_json::to_value(Reply::Ack {
            request_id: "r1".into(),
        })
        .unwrap();
        assert_eq!(ack["type"], "ack");
        assert_eq!(ack["request_id"], "r1");

        let allow = serde_json::to_value(Reply::Verdict {
            request_id: "r1".into(),
            verdict: Verdict::Allow {
                updated_permissions: vec![],
            },
        })
        .unwrap();
        assert_eq!(allow["type"], "verdict");
        assert_eq!(allow["request_id"], "r1");
        assert_eq!(allow["behavior"], "allow");
        assert!(allow["updated_permissions"].is_array());

        let deny = serde_json::to_value(Reply::Verdict {
            request_id: "r1".into(),
            verdict: Verdict::Deny {
                message: Some("needs a rollback step".into()),
            },
        })
        .unwrap();
        assert_eq!(deny["behavior"], "deny");
        assert_eq!(deny["message"], "needs a rollback step");

        let pass = serde_json::to_value(Reply::Verdict {
            request_id: "r1".into(),
            verdict: Verdict::Passthrough,
        })
        .unwrap();
        assert_eq!(pass["behavior"], "passthrough");
    }

    /// Accept must carry exactly one session-scoped `setMode` to auto. A
    /// different destination would write `defaultMode` into the user's settings
    /// file, and a missing update would leave the session in its pre-plan mode.
    #[test]
    fn accept_switches_the_session_to_auto_mode() {
        let Verdict::Allow {
            updated_permissions,
        } = accept_verdict()
        else {
            panic!("accept must be an allow");
        };
        assert_eq!(
            updated_permissions,
            vec![serde_json::json!({
                "type": "setMode",
                "mode": "auto",
                "destination": "session",
            })]
        );
    }

    #[test]
    fn verdict_serializes_to_the_wire_shape() {
        let j = serde_json::to_value(Verdict::Allow {
            updated_permissions: vec![],
        })
        .unwrap();
        assert_eq!(j["behavior"], "allow");
        let j = serde_json::to_value(Verdict::Deny {
            message: Some("no".into()),
        })
        .unwrap();
        assert_eq!(j["behavior"], "deny");
        assert_eq!(j["message"], "no");
        let j = serde_json::to_value(Verdict::Passthrough).unwrap();
        assert_eq!(j["behavior"], "passthrough");
    }
}
