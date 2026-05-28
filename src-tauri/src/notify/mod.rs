// Phase 2: notification dispatch.
//
// One entry point (`dispatcher::on_waiting`) bridges a session's transition into
// the Waiting state to a native Windows toast, behind two gates: suppress when
// the hosting IDE is already the foreground window (the user is already looking
// at it), and debounce repeat toasts for the same session. Every fire and every
// suppression is logged with a reason, so the Phase 2 gate is auditable.

pub mod dispatcher;
