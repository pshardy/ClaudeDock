// `set_session_plan_review` — per-session override for "does this session's plan
// open the plan window?".
//
// Actor-owned state, exactly like mute: this command mutates nothing directly,
// it sends `SetPlanReview` into the watcher actor, which is the single writer of
// the session map. `None` clears the override so the session follows the global
// `plan_review_scope` again. In-memory, lasting the session's lifetime.

use crate::watcher::{WatcherMsg, WatcherTx};
use tauri::State;

/// Set (`Some`) or clear (`None`) the plan-review override for `session_id`.
/// Errors only if the watcher actor has shut down, i.e. the app is exiting.
#[tauri::command]
pub fn set_session_plan_review(
    session_id: String,
    plan_review: Option<bool>,
    tx: State<'_, WatcherTx>,
) -> Result<(), String> {
    tx.send(WatcherMsg::SetPlanReview {
        session_ids: vec![session_id],
        plan_review,
    })
    .map_err(|e| format!("watcher unavailable: {e}"))
}
