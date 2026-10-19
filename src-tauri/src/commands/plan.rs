// Plan review RPC: what the plan window sends back when the user answers.
//
// Every command here ends up firing the `oneshot` a blocked hook helper is
// parked on (see plan::PlanManager). That means a failure to answer is not a
// cosmetic bug — it leaves a Claude Code session waiting. The window therefore
// always sends *something*: accept, reject, or "I'll answer in the terminal".

use crate::plan::{self, PlanManager, PlanPayload, Verdict};
use tauri::{AppHandle, State};

/// The plans currently waiting on the user. Seeds the window on load; live
/// changes arrive as `plan-update`.
#[tauri::command]
pub fn plan_get(plans: State<'_, PlanManager>) -> PlanPayload {
    plans.payload()
}

/// Approve a plan and switch the session to auto mode. The session proceeds
/// without ever showing its own prompt. See `plan::accept_verdict` for what the
/// mode switch does and does not include.
#[tauri::command]
pub fn plan_accept(
    app: AppHandle,
    plans: State<'_, PlanManager>,
    tool_use_id: String,
) -> Result<(), String> {
    plans.decide(&app, &tool_use_id, plan::accept_verdict())
}

/// Reject a plan. `notes` is what the model sees as the reason, so this is also
/// the "here's what to change" channel. An empty note still rejects; the helper
/// substitutes a plain default rather than sending nothing.
#[tauri::command]
pub fn plan_reject(
    app: AppHandle,
    plans: State<'_, PlanManager>,
    tool_use_id: String,
    notes: Option<String>,
) -> Result<(), String> {
    let message = notes
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    plans.decide(&app, &tool_use_id, Verdict::Deny { message })
}

/// Decline to decide here — let Claude Code ask in the terminal as usual. The
/// card stays on screen (now read-only) until the session moves past the plan.
#[tauri::command]
pub fn plan_answer_in_terminal(
    app: AppHandle,
    plans: State<'_, PlanManager>,
    tool_use_id: String,
) -> Result<(), String> {
    plans.decide(&app, &tool_use_id, Verdict::Passthrough)
}

/// Drop a plan from the window entirely. Same passthrough as above, but the card
/// goes away too — used by the card's own dismiss control.
#[tauri::command]
pub fn plan_dismiss(app: AppHandle, plans: State<'_, PlanManager>, tool_use_id: String) {
    plans.dismiss(&app, &tool_use_id);
}

// Closing the window is NOT a command. It arrives as a `CloseRequested` window
// event in lib.rs, which passes everything pending back to the terminal before
// hiding — that way Alt+F4 and the title-bar X are covered too, not just a
// button the frontend remembers to wire up.
