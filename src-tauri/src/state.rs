// Shared application state the watcher actor writes and the Tauri commands read.
//
// The actor remains the single owner of the canonical session map; this registry
// is just a read-only *mirror* of the list it emits, refreshed on every emit.
// Commands (`focus_window`, `get_sessions`) resolve a session by id from here
// instead of reaching into the actor's thread-local map — so the actor keeps its
// lock-free, single-writer discipline and the only shared surface is this tiny,
// read-mostly snapshot (a handful of entries, written once per ~2.5s cycle).

use crate::watcher::{SessionSnapshot, UsageState};
use std::sync::{Arc, Mutex};

/// A clone of the latest emitted session list. Cheap to lock (uncontended) and
/// to clone (small). Wrapped in `Arc` so the actor thread and Tauri's managed
/// state share the same `Mutex`.
pub type SessionRegistry = Arc<Mutex<Vec<SessionSnapshot>>>;

/// Create an empty registry. The actor fills it on its first emit.
pub fn new_registry() -> SessionRegistry {
    Arc::new(Mutex::new(Vec::new()))
}

/// Read the session list, recovering from a poisoned lock.
///
/// The registry is a mirror the actor overwrites whole on every emit, so a
/// thread that panicked while holding this lock still left a valid list behind —
/// the old one or the new one, never half of each. Refusing to read it buys
/// nothing and costs a lot: the readers are the context menus and the
/// plan-review rule, and giving up there would kill both menus for the rest of
/// the run and quietly switch plan review off. The actor's own `emit` already
/// recovers this way; every reader goes through here so they all agree.
pub fn read_registry(
    registry: &SessionRegistry,
) -> std::sync::MutexGuard<'_, Vec<SessionSnapshot>> {
    registry.lock().unwrap_or_else(|p| p.into_inner())
}

/// Mirror of the latest account-usage report (`None` until a status-line event
/// arrives — e.g. API-key setups never produce one). Same single-writer
/// discipline as `SessionRegistry`: the actor writes, `get_usage` reads.
pub type UsageRegistry = Arc<Mutex<Option<UsageState>>>;

pub fn new_usage_registry() -> UsageRegistry {
    Arc::new(Mutex::new(None))
}
