// Embedded terminals: ConPTY shells owned by ClaudeDock, rendered by xterm.js
// in the "terminal" viewport window, managed from the panel's Terminals list.
//
// Why this exists: standalone terminal windows can't be focused reliably
// (Windows Terminal adopts ConPTY shells with no PID linkage to its frame), and
// quick Claude sessions shouldn't require an IDE. A dock-owned shell solves
// both — focus is just showing our own window, and the spawned `claude` is a
// plain CLI session the watcher detects through its best channels (the session
// file's `status` plus hooks). ClaudeDock itself makes no AI calls here: it
// types `claude\r` into the user's own shell on an explicit user action, or
// types the line an external caller sent through the control API
// (`ipc::control`, documented in docs/terminal-api.md).
//
// Shape: the shells do not run in this process. They run in the PTY host,
// `claude-dock-pty-host.exe` (see `crate::ptyhost`), so they keep running while
// this process restarts, which is how the release build is upgraded. The host
// keeps each terminal's replay ring, answers cursor queries while no viewport
// is attached, and reports exits. `TermManager` keeps what the dock shows:
// titles, order, selection, link flags and viewport geometry. It copies that
// into each terminal's `meta` on the host, so a restarted UI gets it back
// through `reattach`.
//
// `ShellPids` is a tiny shared pid→terminal-id map (same pattern as
// `state::SessionRegistry`): the watcher reads it at session discovery to tag
// sessions running inside dock terminals, without ever touching the manager's
// lock. PIDs leave the map the moment the shell's exit is reported, so a
// recycled PID can never mis-associate.
//
// Lock discipline: requests to the host are made OUTSIDE the `TermState` lock,
// except the fire-and-forget sends (input, resize, meta, attach), which only
// queue a frame. `ShellPids` is a leaf lock.
//
// One event, whole payload: every mutation emits `terminals-update` with the
// full list + current selection (mirroring the `sessions-update` philosophy);
// `term_list` seeds the same shape. Selection lives here in Rust so it
// survives webview reloads.

pub mod placement;
pub mod size;

use crate::logging;
use crate::nav::{self, NavEntry};
use crate::ptyhost::client::{HostConn, HostEvent, Hosts};
use crate::ptyhost::fanout::{Viewer, ViewerId};
use portable_pty::CommandBuilder;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Visual gutter between the panel and the viewport, physical px.
const GAP: i32 = 8;
/// The size a new terminal starts at. The viewport resizes it to fit as soon
/// as it shows the terminal.
const START_ROWS: u16 = 30;
const START_COLS: u16 = 120;
/// How long "Quit and close terminals" waits for each host to close its
/// terminals and exit.
const SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// pid → terminal id for every *live* dock shell. Written by this module
/// (insert on create, remove on exit/close), read by the watcher at session
/// discovery. Kept separate from `TermManager` so the actor never contends
/// with PTY work.
pub type ShellPids = Arc<Mutex<HashMap<u32, String>>>;

pub fn new_shell_pids() -> ShellPids {
    Arc::new(Mutex::new(HashMap::new()))
}

/// The dock terminal hosting `session_pid`, if any: walk the session's parent
/// chain for one of our live shell PIDs. Called by the watcher actor once per
/// session at discovery — the chain is stable for the session's lifetime, and
/// the shell registers here milliseconds after spawn, seconds before the
/// session file can exist, so discovery never races the registration.
pub fn find_dock_terminal(session_pid: u32, pids: &ShellPids) -> Option<String> {
    let map = pids.lock().unwrap_or_else(|p| p.into_inner());
    if map.is_empty() {
        return None;
    }
    let candidates: std::collections::HashSet<u32> = map.keys().copied().collect();
    let hit = crate::win::find_ancestor_in(session_pid, &candidates)?;
    map.get(&hit).cloned()
}

/// One terminal as the frontend sees it (rides `terminals-update` / `term_list`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct TermInfo {
    pub id: String,
    /// Normalized (backslash) working directory the shell started in.
    pub cwd: String,
    /// Display name; defaults to the cwd's folder name, renameable.
    pub title: String,
    /// The repo `cwd` sits in, resolved at creation and again when a restarted
    /// UI reattaches the terminal, because the cwd never changes. The panel
    /// groups terminals under it, the same way it groups sessions. For a linked
    /// worktree it is the main checkout. `None` when no `.git` exists above the
    /// folder; the panel then groups by the folder itself.
    pub repo_root: Option<String>,
    /// The linked worktree `cwd` sits in, with its branch, or `None` outside a
    /// worktree. Resolved at the same times as `repo_root`, so the branch can
    /// be out of date if the worktree switched branches since.
    pub worktree: Option<crate::repo::Worktree>,
    pub shell_pid: u32,
    pub created_at: i64,
    /// False once the shell process has exited (scrollback stays viewable).
    pub alive: bool,
    pub exit_code: Option<u32>,
    /// Whether the viewport is linked to the dock panel while this terminal is
    /// selected. Linked, dragging either window moves both (`win::link_drag`),
    /// and showing the viewport restores its offset from the panel. Unlinked,
    /// each window drags alone and the viewport reopens where it was left. New
    /// terminals start linked. The flag lives only as long as the terminal.
    pub linked: bool,
    /// The rows and columns the viewport must show this terminal at, while a
    /// dock on another PC decides its size (see `size`). `None` otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imposed_size: Option<size::Grid>,
}

/// The visible rects of the viewport and the panel, recorded the last time
/// this terminal's viewport was placed, moved or resized. `show_viewport`
/// reads it to put the viewport back: relative to the panel when the terminal
/// is linked, at `vp` itself when it is not.
#[derive(Debug, Clone, Copy)]
struct ViewportMemory {
    vp: placement::Rect,
    panel: placement::Rect,
}

/// The whole-state payload both webviews mirror.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TerminalsPayload {
    pub terminals: Vec<TermInfo>,
    /// The id of a terminal in `terminals`, or the key of a terminal on
    /// another PC.
    pub selected: Option<String>,
    /// The link flag of the selected terminal, when it is on another PC.
    pub remote_linked: Option<bool>,
}

struct Term {
    info: TermInfo,
    /// The PTY host that runs this terminal's shell.
    host: Arc<HostConn>,
    /// `None` until the viewport is first shown for this terminal.
    geometry: Option<ViewportMemory>,
    /// The `meta` last sent to the host, so `sync_meta` sends only changes.
    sent_meta: Option<serde_json::Value>,
    size: size::SizeShare,
    tool: Option<ToolMark>,
    /// Held while a program types, so that two of them don't mix their text.
    typing: Arc<Mutex<()>>,
}

/// What the dock stores with each terminal on its PTY host, so a restarted UI
/// can show the terminal as it was. The host never reads it. Every field has a
/// default, so meta written by an older UI, or none at all, still loads.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct TermMeta {
    cwd: String,
    title: String,
    repo_root: Option<String>,
    created_at: i64,
    linked: bool,
    /// The viewport and panel rects of `ViewportMemory`, each as x, y, w, h.
    geometry: Option<[[i32; 4]; 2]>,
    /// The terminal's position in the panel's row order.
    order: usize,
    selected: bool,
    /// Set for a terminal that a program opened through the control API.
    tool: Option<ToolMark>,
}

/// Marks a terminal that a program opened through the control API. Programs may
/// type only into these, never into a terminal that the user opened.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct ToolMark {
    /// The program's name for its request. A repeated request with the same key
    /// gets this terminal and opens no second one.
    key: Option<String>,
}

/// What a program can add when it opens a terminal through the control API.
#[derive(Debug, Default)]
pub struct ToolStart {
    pub key: Option<String>,
    /// Environment variables for the shell. They must pass `check_env`.
    pub env: Vec<(String, String)>,
}

/// Why `create_for_tool` opened nothing.
#[derive(Debug, PartialEq)]
pub enum ToolStartError {
    /// The key belongs to a terminal that has been closed since.
    Closed,
    Failed(String),
}

/// Why `tool_input` typed nothing.
#[derive(Debug, PartialEq)]
pub enum ToolInputError {
    /// The terminal isn't open, or its shell has ended.
    Gone(String),
    /// The user opened this terminal, not a program.
    NotAllowed,
}

/// The most characters that a program's environment variables may have together.
const MAX_ENV: usize = 32 * 1024;

/// How long the key of a closed terminal is remembered. A repeated request that
/// arrives late must not start the same work again.
const CLOSED_KEY_KEPT_MS: i64 = 24 * 60 * 60 * 1000;

impl TermMeta {
    fn of(t: &Term, order: usize, selected: bool) -> Self {
        let rect = |r: placement::Rect| [r.x, r.y, r.w, r.h];
        TermMeta {
            cwd: t.info.cwd.clone(),
            title: t.info.title.clone(),
            repo_root: t.info.repo_root.clone(),
            created_at: t.info.created_at,
            linked: t.info.linked,
            geometry: t.geometry.map(|g| [rect(g.vp), rect(g.panel)]),
            order,
            selected,
            tool: t.tool.clone(),
        }
    }

    fn geometry(&self) -> Option<ViewportMemory> {
        let rect = |a: [i32; 4]| placement::Rect { x: a[0], y: a[1], w: a[2], h: a[3] };
        self.geometry.map(|[vp, panel]| ViewportMemory { vp: rect(vp), panel: rect(panel) })
    }
}

/// What a new terminal types into its shell once the shell is up. The line is
/// typed rather than passed as the shell's own command, so the shell outlives
/// whatever runs and the row stays usable afterwards.
pub enum Startup<'a> {
    /// A bare shell. Nothing is typed.
    Shell,
    /// `claude`, or `claude --resume <id>` when `resume` names a conversation
    /// that still exists on disk (see `create`).
    Claude { resume: Option<&'a str> },
    /// One line supplied by an external caller through the control API. It must
    /// pass `check_command_line`; `create` rejects it otherwise.
    Command(&'a str),
}

struct TermState {
    terms: HashMap<String, Term>,
    /// Display order of the keys in `terms`, newest appended. `HashMap` has no
    /// order of its own, so this is where the panel's row order lives; the user
    /// rewrites it by dragging rows. `payload()` is the only reader.
    order: Vec<String>,
    /// The terminal the viewport shows: a key of `terms`, or the key of a
    /// terminal on another PC (`remote::view_key`).
    selected: Option<String>,
    /// How the viewport shows the terminals of other PCs, by view key. An entry
    /// is added when one is first selected.
    remote_views: HashMap<String, RemoteView>,
    /// The request keys of closed terminals, with the time of closing in epoch
    /// ms. They are kept in memory only, for `CLOSED_KEY_KEPT_MS`.
    closed_keys: Vec<(String, i64)>,
}

/// The viewport state of a terminal on another PC. It is kept in memory only.
struct RemoteView {
    linked: bool,
    geometry: Option<ViewportMemory>,
}

impl TermState {
    /// The link flag and the remembered geometry of a local or remote terminal.
    fn view(&mut self, key: &str) -> Option<(&mut bool, &mut Option<ViewportMemory>)> {
        if let Some(t) = self.terms.get_mut(key) {
            return Some((&mut t.info.linked, &mut t.geometry));
        }
        self.remote_views.get_mut(key).map(|v| (&mut v.linked, &mut v.geometry))
    }
}

pub struct TermManager {
    state: Mutex<TermState>,
    hosts: Hosts,
    /// Hosts that could not be connected or listed at startup. Their terminals
    /// are unknown to the dock, so the dock never ends those hosts: not when
    /// retiring drained hosts, and not on "Close terminals".
    unlisted: Mutex<HashSet<String>>,
    /// Exits a host reported for a terminal the manager had not registered
    /// yet. A shell can exit before its `Spawned` reply arrives, or between
    /// `reattach` reading the list and registering the terminal. Applied and
    /// removed when the terminal is registered. Lock order: after `state`.
    early_exits: Mutex<HashMap<String, u32>>,
    /// Held while a terminal with a request key is opened, so that two requests
    /// with one key can't both find no terminal. Lock order: before `state`.
    opening_keyed: Mutex<()>,
}

impl TermManager {
    /// The manager, with no terminals yet. `reattach` then picks up the
    /// terminals of PTY hosts that are already running. Host events, such as a
    /// shell exiting, reach the manager through `app`'s managed state.
    pub fn new<R: Runtime>(app: &AppHandle<R>, pids: &ShellPids) -> Self {
        let log_path = app
            .path()
            .app_data_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("pty-host.log");
        let handle = app.clone();
        let pids = pids.clone();
        let hosts = Hosts::new(log_path, move |event| {
            if let Some(mgr) = handle.try_state::<TermManager>() {
                mgr.on_host_event(&handle, &pids, event);
            }
        });
        TermManager {
            state: Mutex::new(TermState { terms: HashMap::new(), order: Vec::new(), selected: None, remote_views: HashMap::new(), closed_keys: Vec::new() }),
            hosts,
            unlisted: Mutex::new(HashSet::new()),
            early_exits: Mutex::new(HashMap::new()),
            opening_keyed: Mutex::new(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TermState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Marks `term` as exited if its host already reported its exit, or if its
    /// host is gone. Called with the `state` lock held, as the terminal is
    /// registered, so no exit report can fall between the check and the insert.
    fn settle_new(&self, term: &mut Term) {
        let early = self.early_exits.lock().unwrap_or_else(|p| p.into_inner()).remove(&term.info.id);
        if let Some(code) = early {
            term.info.alive = false;
            term.info.exit_code = Some(code);
        } else if !term.host.is_alive() {
            term.info.alive = false;
        }
    }

    fn is_unlisted(&self, build: &str) -> bool {
        self.unlisted.lock().unwrap_or_else(|p| p.into_inner()).contains(build)
    }

    /// Adds the terminals of every PTY host that is already running, as they
    /// were when the previous UI process ended: titles, order, selection,
    /// link flags and viewport geometry come from each terminal's `meta`.
    /// Called once at startup, before the watcher starts, so `ShellPids` is
    /// complete when the watcher first links sessions to terminals.
    pub fn reattach<R: Runtime>(&self, app: &AppHandle<R>, pids: &ShellPids) {
        let mut found: Vec<(TermMeta, Term)> = Vec::new();
        let (hosts, failed) = self.hosts.connect_running();
        self.unlisted.lock().unwrap_or_else(|p| p.into_inner()).extend(failed);
        for host in hosts {
            let entries = match host.list() {
                Ok(e) => e,
                Err(e) => {
                    logging::log(&format!(
                        "TERM reattach build={} failed: {e}; its terminals stay running but hidden",
                        host.build
                    ));
                    self.unlisted.lock().unwrap_or_else(|p| p.into_inner()).insert(host.build.clone());
                    continue;
                }
            };
            for e in entries {
                let meta: TermMeta = serde_json::from_value(e.meta.clone()).unwrap_or_default();
                let title = if meta.title.is_empty() { e.id.clone() } else { meta.title.clone() };
                // Resolved again rather than read from the meta. A UI from
                // before worktree grouping stored a worktree's own folder as
                // `repo_root`, and resolving is cheap. The stored value covers a
                // cwd that has since been deleted, where the walk finds nothing.
                let repo = crate::repo::root_of_path(&meta.cwd);
                let info = TermInfo {
                    id: e.id.clone(),
                    cwd: meta.cwd.clone(),
                    title,
                    worktree: repo.as_ref().and_then(|r| r.worktree.clone()),
                    repo_root: repo.map(|r| r.root).or_else(|| meta.repo_root.clone()),
                    shell_pid: e.shell_pid,
                    created_at: meta.created_at,
                    alive: e.alive,
                    exit_code: e.exit_code,
                    linked: meta.linked,
                    imposed_size: None,
                };
                let term = Term { info, host: host.clone(), geometry: meta.geometry(), sent_meta: Some(e.meta), size: Default::default(), tool: meta.tool.clone(), typing: Default::default() };
                found.push((meta, term));
            }
        }
        if found.is_empty() {
            self.retire_drained_hosts();
            return;
        }
        found.sort_by(|(a, ta), (b, tb)| {
            a.order.cmp(&b.order).then_with(|| ta.info.created_at.cmp(&tb.info.created_at))
        });
        {
            let mut st = self.lock();
            let mut map = pids.lock().unwrap_or_else(|p| p.into_inner());
            for (meta, mut term) in found {
                let id = term.info.id.clone();
                self.settle_new(&mut term);
                if term.info.alive {
                    map.insert(term.info.shell_pid, id.clone());
                }
                if meta.selected && st.selected.is_none() {
                    st.selected = Some(id.clone());
                }
                logging::log(&format!(
                    "TERM reattach id={id} host={} pid={} alive={}",
                    term.host.build, term.info.shell_pid, term.info.alive
                ));
                st.order.push(id.clone());
                st.terms.insert(id, term);
            }
        }
        // The back/forward history starts at the terminal that was showing.
        let selected = self.lock().selected.clone();
        if let Some(id) = selected {
            nav::visit_terminal(app, &id);
        }
        self.retire_drained_hosts();
        self.emit(app);
    }

    /// Tells each host from an older build to exit once no terminal the dock
    /// shows runs on it. New terminals always go to this build's own host, so
    /// an older host only ever loses terminals. Its own idle rule cannot end it
    /// while this UI is connected, so the UI ends it. This build's own host
    /// stays, ready for the next terminal.
    fn retire_drained_hosts(&self) {
        let in_use: Vec<String> = self.lock().terms.values().map(|t| t.host.build.clone()).collect();
        for host in self.hosts.all() {
            if host.build != crate::ptyhost::proto::BUILD_ID
                && !in_use.contains(&host.build)
                && !self.is_unlisted(&host.build)
            {
                logging::log(&format!("PTYHOST retire build={} pid={}: no terminals left", host.build, host.pid));
                host.retire();
            }
        }
    }

    /// Acts on a report from a PTY host.
    fn on_host_event<R: Runtime>(&self, app: &AppHandle<R>, pids: &ShellPids, event: HostEvent) {
        match event {
            HostEvent::Exited { build, id, code } => {
                let pid = {
                    let mut st = self.lock();
                    match st.terms.get_mut(&id).filter(|t| t.host.build == build) {
                        Some(t) => {
                            t.info.alive = false;
                            t.info.exit_code = Some(code);
                            Some(t.info.shell_pid)
                        }
                        None => {
                            // Not registered yet: the reply that registers it
                            // may still be on its way. It can also be a
                            // terminal the dock is closing right now, whose exit
                            // the host saw first (`close` removes that entry),
                            // or one on a host the dock could not list. Each
                            // terminal exits once, so the map stays small.
                            self.early_exits
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .insert(id.clone(), code);
                            None
                        }
                    }
                };
                // Nothing to mark yet, so nothing to emit.
                if let Some(pid) = pid {
                    pids.lock().unwrap_or_else(|p| p.into_inner()).remove(&pid);
                    logging::log(&format!("TERM exit id={id} code={code}"));
                    self.emit(app);
                }
            }
            HostEvent::Lost { build } => {
                // Every shell on that host died with it. Keep the rows, marked
                // as exited, so the user sees what happened.
                let dead: Vec<u32> = {
                    let mut st = self.lock();
                    st.terms
                        .values_mut()
                        .filter(|t| t.host.build == build && t.info.alive)
                        .map(|t| {
                            t.info.alive = false;
                            t.info.shell_pid
                        })
                        .collect()
                };
                if !dead.is_empty() {
                    let mut map = pids.lock().unwrap_or_else(|p| p.into_inner());
                    for pid in &dead {
                        map.remove(pid);
                    }
                    drop(map);
                    logging::log(&format!("TERM host lost build={build}, {} terminal(s) ended", dead.len()));
                    self.emit(app);
                }
            }
        }
    }

    /// Closes every terminal and stops every PTY host. "Quit and close
    /// terminals" calls this before the app exits. A host whose terminals the
    /// dock could not list may hold terminals the user never saw, so it is not
    /// stopped. Only the terminals the dock itself registered on it are closed.
    /// Blocks until each host has gone or `SHUTDOWN_WAIT` has passed.
    pub fn shutdown_hosts(&self) {
        let known: Vec<(String, Arc<HostConn>)> =
            self.lock().terms.iter().map(|(id, t)| (id.clone(), t.host.clone())).collect();
        for host in self.hosts.all() {
            if self.is_unlisted(&host.build) {
                for (id, _) in known.iter().filter(|(_, h)| Arc::ptr_eq(h, &host)) {
                    let _ = host.close(id);
                }
            } else {
                host.shutdown(SHUTDOWN_WAIT);
            }
        }
    }

    /// Makes sure every host holds the latest `meta` before this process exits
    /// and leaves the terminals running, as on a takeover or "Keep running".
    /// Records the viewport's current place first, because a move that skips
    /// the drag loop, such as Aero Snap, is not recorded otherwise. `SetMeta`
    /// frames are written by an async task, so one `List` round trip per host
    /// then confirms that they arrived: a host handles frames in order. Blocks
    /// for up to the reply timeout per host, so it must not run on an async task.
    pub fn flush_before_exit<R: Runtime>(&self, app: &AppHandle<R>) {
        self.remember_geometry(app);
        self.sync_meta();
        for host in self.hosts.all() {
            if let Err(e) = host.list() {
                logging::log(&format!("TERM flush build={}: {e}", host.build));
            }
        }
    }

    /// Spawn a shell in `cwd`, type the `startup` line into it, and register
    /// it. The PTY spawn happens before any lock is taken.
    ///
    /// `title` replaces the default folder-name title verbatim, with no " (2)"
    /// suffix (the same rule as `rename`). `select` shows and focuses the new
    /// terminal, which is what every panel gesture wants; the control API can
    /// pass false to add the row without changing the selection.
    pub fn create<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        pids: &ShellPids,
        cwd: &str,
        startup: Startup<'_>,
        title: Option<&str>,
        select: bool,
    ) -> Result<TermInfo, String> {
        self.open(app, pids, cwd, startup, title, select, None)
    }

    /// `create` for a program. Returns whether the terminal existed already,
    /// because an earlier request had the same key.
    #[allow(clippy::too_many_arguments)]
    pub fn create_for_tool<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        pids: &ShellPids,
        cwd: &str,
        startup: Startup<'_>,
        title: Option<&str>,
        select: bool,
        tool: ToolStart,
    ) -> Result<(TermInfo, bool), ToolStartError> {
        let _opening = tool.key.is_some().then(|| self.opening_keyed.lock().unwrap_or_else(|p| p.into_inner()));
        if let Some(key) = tool.key.as_deref() {
            let mut st = self.lock();
            let has_key = |t: &&Term| t.tool.as_ref().is_some_and(|m| m.key.as_deref() == Some(key));
            if let Some(term) = st.terms.values().find(has_key) {
                return Ok((term.info.clone(), true));
            }
            forget_old_keys(&mut st.closed_keys, chrono::Utc::now().timestamp_millis());
            if st.closed_keys.iter().any(|(k, _)| k == key) {
                return Err(ToolStartError::Closed);
            }
            drop(st);
            match self.hidden_key(key) {
                Ok(false) => {}
                Ok(true) => {
                    return Err(ToolStartError::Failed(
                        "This request key opened a terminal that the dock can't show. Restart the dock.".to_string(),
                    ))
                }
                Err(e) => {
                    return Err(ToolStartError::Failed(format!(
                        "The dock can't tell whether this request key was used before: {e}"
                    )))
                }
            }
        }
        self.open(app, pids, cwd, startup, title, select, Some(tool))
            .map(|info| (info, false))
            .map_err(ToolStartError::Failed)
    }

    /// Whether a terminal with this request key runs on a host that `reattach`
    /// could not read. Fails if such a host still can't be read.
    fn hidden_key(&self, key: &str) -> Result<bool, String> {
        let hidden = self.unlisted.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if hidden.is_empty() {
            return Ok(false);
        }
        let (added, failed) = self.hosts.connect_running();
        // The dock shows none of their terminals, so it must not end these
        // hosts either.
        self.unlisted.lock().unwrap_or_else(|p| p.into_inner()).extend(added.iter().map(|h| h.build.clone()));
        if failed.iter().any(|build| hidden.contains(build)) {
            return Err("a terminal host doesn't answer.".to_string());
        }
        for host in self.hosts.all().iter().filter(|h| hidden.contains(&h.build)) {
            let found = host.list()?.into_iter().any(|e| {
                let meta: TermMeta = serde_json::from_value(e.meta).unwrap_or_default();
                meta.tool.is_some_and(|m| m.key.as_deref() == Some(key))
            });
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Types into a terminal that a program opened. The pieces are sent one by
    /// one with a pause between them. Claude Code takes a text and an Enter that
    /// arrive together for a paste, and doesn't send the message.
    pub fn tool_input(&self, id: &str, pieces: &[String]) -> Result<(), ToolInputError> {
        let gone = |e: &str| ToolInputError::Gone(e.to_string());
        let typing = {
            let st = self.lock();
            let term = st.terms.get(id).ok_or_else(|| gone("That terminal is no longer open."))?;
            if term.tool.is_none() {
                return Err(ToolInputError::NotAllowed);
            }
            if !term.info.alive {
                return Err(gone("The shell in that terminal has ended."));
            }
            term.typing.clone()
        };
        let _typing = typing.lock().unwrap_or_else(|p| p.into_inner());
        for (i, piece) in pieces.iter().enumerate() {
            if i > 0 {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            self.write_bytes(id, piece.as_bytes()).map_err(ToolInputError::Gone)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn open<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        pids: &ShellPids,
        cwd: &str,
        startup: Startup<'_>,
        title: Option<&str>,
        select: bool,
        tool: Option<ToolStart>,
    ) -> Result<TermInfo, String> {
        let cwd = normalize_cwd(cwd)?;
        if let Startup::Command(line) = startup {
            check_command_line(line)?;
        }
        let shell = detect_shell();
        // Minted before the spawn so the shell can carry its own id.
        let ts = chrono::Utc::now().timestamp_millis();
        let id = next_id(ts);
        let repo = crate::repo::root_of_path(&cwd);
        let mut info = TermInfo {
            id: id.clone(),
            cwd: cwd.clone(),
            title: default_title(&cwd),
            worktree: repo.as_ref().and_then(|r| r.worktree.clone()),
            repo_root: repo.map(|r| r.root),
            shell_pid: 0,
            created_at: ts,
            alive: true,
            exit_code: None,
            linked: true,
            imposed_size: None,
        };
        {
            // Same-folder terminals (the common quick-session pattern) get a
            // " (2)" suffix so the list stays tellable apart. A caller-chosen
            // title is kept exactly as given.
            let st = self.lock();
            match title.map(str::trim).filter(|t| !t.is_empty()) {
                Some(t) => info.title = t.to_string(),
                None => {
                    let existing: Vec<String> =
                        st.terms.values().map(|t| t.info.title.clone()).collect();
                    info.title = dedup_title(&existing, &info.title);
                }
            }
        }

        let (mark, env) = match tool {
            Some(t) => (Some(ToolMark { key: t.key }), t.env),
            None => (None, Vec::new()),
        };
        let host = self.hosts.own()?;
        // The meta goes with the spawn, so even a UI that dies right after
        // this call leaves the next UI enough to show the terminal.
        let meta = TermMeta {
            cwd: cwd.clone(),
            title: info.title.clone(),
            repo_root: info.repo_root.clone(),
            created_at: ts,
            linked: true,
            geometry: None,
            order: usize::MAX,
            selected: false,
            tool: mark.clone(),
        };
        let meta = serde_json::to_value(&meta).unwrap_or_default();
        let shell_pid = host.spawn(&id, &shell, &cwd, shell_env(&id, env), START_ROWS, START_COLS, meta.clone())?;
        info.shell_pid = shell_pid;
        let line = startup_line(app, &cwd, &startup);
        if let Some(line) = &line {
            // The console input buffer holds the line until the shell reads it,
            // so writing immediately after spawn is race-free.
            let _ = host.input(&id, format!("{line}\r").as_bytes());
        }

        {
            // The pid goes into `ShellPids` under the same lock as the
            // registration, so an exit report cannot slip in between and
            // leave a dead shell's pid behind.
            let mut st = self.lock();
            let mut term = Term { info: info.clone(), host, geometry: None, sent_meta: Some(meta), size: Default::default(), tool: mark, typing: Default::default() };
            self.settle_new(&mut term);
            if term.info.alive {
                pids.lock().unwrap_or_else(|p| p.into_inner()).insert(shell_pid, id.clone());
            }
            info = term.info.clone();
            st.terms.insert(id.clone(), term);
            st.order.push(id.clone());
        }

        // A caller's command can carry a secret (an env value set inline), so
        // only its length reaches debug.log. The dock's own lines are logged.
        let logged_line = match (&startup, &line) {
            (_, None) => "-".to_string(),
            (Startup::Command(_), Some(l)) => format!("<command, {} chars>", l.chars().count()),
            (_, Some(l)) => l.clone(),
        };
        logging::log(&format!(
            "TERM create id={id} shell={shell} pid={shell_pid} select={select} \
             line={logged_line} cwd={cwd}"
        ));
        if select {
            // A fresh terminal is what the user wants to look at: select it,
            // which shows + focuses the viewport beside the panel (and emits the
            // update for both webviews — no separate emit needed). Can't fail
            // right after the insert above, but a failure would only mean
            // "created, not shown".
            let _ = self.select(app, Some(id));
        } else {
            self.emit(app);
        }
        Ok(info)
    }

    /// Tear a terminal down: ConPTY closes (which terminates attached console
    /// clients, a running `claude` included) and the entry disappears.
    pub fn close<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        pids: &ShellPids,
        id: &str,
    ) -> Result<(), String> {
        let (term, was_selected) = {
            let mut st = self.lock();
            let term = st
                .terms
                .remove(id)
                .ok_or_else(|| "That terminal is no longer open.".to_string())?;
            st.order.retain(|x| x != id);
            if let Some(key) = term.tool.as_ref().and_then(|m| m.key.clone()) {
                let now = chrono::Utc::now().timestamp_millis();
                forget_old_keys(&mut st.closed_keys, now);
                st.closed_keys.push((key, now));
            }
            let was_selected = st.selected.as_deref() == Some(id);
            if was_selected {
                st.selected = None;
            }
            (term, was_selected)
        };
        pids.lock().unwrap_or_else(|p| p.into_inner()).remove(&term.info.shell_pid);

        // The host closes the pseudoconsole, which terminates its console
        // clients, a running `claude` included. A host that is already gone
        // took the shell with it, so the row is removed either way.
        if let Err(e) = term.host.close(id) {
            logging::log(&format!("TERM close id={id}: host said: {e}"));
        }
        // The host may have reported this shell's exit just before the close
        // reached it. No row is left to apply that report to.
        self.early_exits.lock().unwrap_or_else(|p| p.into_inner()).remove(id);

        if was_selected {
            if let Some(vp) = app.get_webview_window("terminal") {
                let _ = vp.hide();
            }
            set_link_enabled(false);
        }
        logging::log(&format!("TERM close id={id}"));
        nav::retain(app, |e| !matches!(e, NavEntry::Terminal { id: x } if x == id));
        self.retire_drained_hosts();
        self.emit(app);
        Ok(())
    }

    /// "Promote to full terminal": hand the session off to a standalone OS
    /// terminal that outlives ClaudeDock, then drop the dock's copy of it.
    ///
    /// A live ConPTY can't be migrated between processes (the pseudoconsole is
    /// owned by whoever created it — us), so this is a *resume hand-off*: the
    /// standalone terminal re-attaches to the conversation via
    /// `claude --resume <id>`. The whole transcript is preserved on disk; the
    /// only thing a restart loses is an in-flight turn. `resume_session_id` is
    /// the live session the panel sees inside this terminal, if any; it's gated
    /// by the same transcript check as `create`, so a bare shell or a
    /// vanished conversation degrades to a plain terminal opened in the folder.
    ///
    /// The standalone terminal is launched FIRST: only once it has actually
    /// started do we close the managed terminal, so a launch failure can never
    /// kill the user's running session.
    pub fn promote<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        pids: &ShellPids,
        id: &str,
        resume_session_id: Option<&str>,
    ) -> Result<(), String> {
        let cwd = {
            let st = self.lock();
            st.terms
                .get(id)
                .ok_or_else(|| "That terminal is no longer open.".to_string())?
                .info
                .cwd
                .clone()
        };
        // Same guard as `create`'s resume path: well-formed id (Claude's
        // session_ids are UUIDs, so the char allowlist closes off injection
        // into the launched command) AND its conversation still exists on disk.
        let resume = resume_session_id.filter(|&sid| {
            !sid.is_empty()
                && sid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && resume_transcript_exists(app, &cwd, sid)
        });

        #[cfg(windows)]
        spawn_standalone_terminal(&cwd, resume)?;
        #[cfg(not(windows))]
        {
            let _ = resume;
            return Err("Promote to full terminal is only supported on Windows.".to_string());
        }

        logging::log(&format!(
            "TERM promote id={id} resume={} cwd={cwd}",
            resume.unwrap_or("-")
        ));
        // The standalone terminal has been launched (it resumes the session
        // from the transcript): drop the dock's copy now — graceful ConPTY
        // teardown kills the old shell/claude, which also stops it writing the
        // transcript the new one is about to read.
        self.close(app, pids, id)
    }

    /// Keystrokes from xterm.js, verbatim. Never translate `\r` → `\r\n`:
    /// ConPTY cooks input itself and a doubled newline double-executes.
    pub fn write(&self, id: &str, data: &str) -> Result<(), String> {
        let host = {
            let mut st = self.lock();
            let t = st.terms.get_mut(id).ok_or_else(|| "That terminal is no longer open.".to_string())?;
            // While another window decides the size, the viewport asks for it
            // with `term_take_size`. Otherwise this only records the use, so a
            // dock that reconnects doesn't take the size away.
            if t.size.imposed_on(ViewerId::Local).is_none() {
                let _ = t.size.used(ViewerId::Local);
            }
            t.host.clone()
        };
        host.input(id, data.as_bytes())
    }

    pub fn write_bytes(&self, id: &str, data: &[u8]) -> Result<(), String> {
        self.host_of(id)?.input(id, data)
    }

    /// Records the size that `viewer` has room for, and resizes the terminal
    /// if that viewer decides its size (see `size`).
    pub fn resize<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        id: &str,
        viewer: ViewerId,
        grid: size::Grid,
    ) -> Result<(), String> {
        self.share_size(app, id, |s| s.want(viewer, grid))
    }

    /// The user works with this terminal in `viewer` now, so that viewer
    /// decides its size from here on.
    pub fn mark_used<R: Runtime>(&self, app: &AppHandle<R>, id: &str, viewer: ViewerId) -> Result<(), String> {
        self.share_size(app, id, |s| s.used(viewer))
    }

    /// A dock on another PC reconnected. It decides the size again if it did
    /// before and nobody used the terminal since.
    pub fn reclaim_size<R: Runtime>(&self, app: &AppHandle<R>, id: &str, viewer: ViewerId) -> Result<(), String> {
        self.share_size(app, id, |s| s.reclaim(viewer))
    }

    /// Streams a terminal's output to a dock on another PC, beside the
    /// viewport: the replay ring first, then live output.
    pub fn attach_remote(&self, id: &str, viewer: u64, sink: Box<dyn Viewer>) -> Result<(), String> {
        self.host_of(id)?.attach_viewer(id, ViewerId::Remote(viewer), sink)
    }

    /// Stops streaming to a dock on another PC. The viewport decides the size
    /// again if that dock did.
    pub fn detach_remote<R: Runtime>(&self, app: &AppHandle<R>, id: &str, viewer: u64) {
        let viewer = ViewerId::Remote(viewer);
        if let Ok(host) = self.host_of(id) {
            host.detach_viewer(id, viewer);
            let _ = self.share_size(app, id, |s| s.left(viewer));
        }
    }

    /// Changes who shares a terminal's size, gives the terminal the size that
    /// results, and tells the windows when the viewport's own size no longer
    /// counts, or counts again. The resize is queued under the lock, so two
    /// changes at once reach the host in the order they were decided.
    fn share_size<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        id: &str,
        change: impl FnOnce(&mut size::SizeShare) -> Option<size::Grid>,
    ) -> Result<(), String> {
        let (result, changed) = {
            let mut st = self.lock();
            let t = st.terms.get_mut(id).ok_or_else(|| "That terminal is no longer open.".to_string())?;
            let result = match change(&mut t.size) {
                Some((rows, cols)) => t.host.resize(id, rows, cols),
                None => Ok(()),
            };
            let imposed = t.size.imposed_on(ViewerId::Local);
            (result, std::mem::replace(&mut t.info.imposed_size, imposed) != imposed)
        };
        if changed {
            self.emit(app);
        } else {
            // The size that another PC's dock must show can still be new.
            crate::remote::server::terminals_changed(app);
        }
        result
    }

    /// The terminals as the dock on another PC gets them.
    pub fn remote_list(&self, viewer: u64) -> Vec<crate::remote::proto::RemoteTerm> {
        let terminals = self.payload().terminals;
        let st = self.lock();
        terminals
            .into_iter()
            .map(|t| crate::remote::proto::RemoteTerm {
                imposed_size: st.terms.get(&t.id).and_then(|x| x.size.imposed_on(ViewerId::Remote(viewer))),
                id: t.id,
                title: t.title,
                cwd: t.cwd,
                alive: t.alive,
                exit_code: t.exit_code,
                created_at: t.created_at,
            })
            .collect()
    }

    /// A terminal on another PC closed. If the viewport shows it, it is hidden.
    pub fn forget_view<R: Runtime>(&self, app: &AppHandle<R>, key: &str) {
        let was_selected = {
            let mut st = self.lock();
            st.remote_views.remove(key);
            let was_selected = st.selected.as_deref() == Some(key);
            if was_selected {
                st.selected = None;
            }
            was_selected
        };
        nav::retain(app, |e| !matches!(e, NavEntry::Terminal { id } if id == key));
        if was_selected {
            if let Some(vp) = app.get_webview_window("terminal") {
                let _ = vp.hide();
            }
            set_link_enabled(false);
            self.emit(app);
        }
    }

    /// Bind the viewport's output channel. The host sends the replay ring
    /// first and then live output, with no gap and no duplicate. From then on
    /// the viewport's xterm.js answers the shell's cursor queries, also while
    /// a dock on another PC shows the same terminal.
    pub fn attach(&self, id: &str, channel: Channel<InvokeResponseBody>) -> Result<(), String> {
        self.host_of(id)?.attach(id, channel)
    }

    /// Whether terminal `id` is still listed, running or exited. `id` can also
    /// be the key of a terminal on another PC that was selected before.
    pub fn contains(&self, id: &str) -> bool {
        self.lock().view(id).is_some()
    }

    fn host_of(&self, id: &str) -> Result<Arc<HostConn>, String> {
        self.lock()
            .terms
            .get(id)
            .map(|t| t.host.clone())
            .ok_or_else(|| "That terminal is no longer open.".to_string())
    }

    /// Select a terminal (show + position the viewport) or deselect (hide it).
    pub fn select<R: Runtime>(&self, app: &AppHandle<R>, id: Option<String>) -> Result<(), String> {
        match id {
            Some(id) => {
                // The outgoing terminal keeps where its viewport ended up,
                // including moves that skip the drag loop, such as Aero Snap.
                self.remember_geometry(app);
                let remote = crate::remote::is_view_key(&id)
                    && app
                        .try_state::<crate::remote::client::RemoteManager>()
                        .is_some_and(|m| m.contains(&id));
                {
                    let mut st = self.lock();
                    if remote {
                        st.remote_views
                            .entry(id.clone())
                            .or_insert(RemoteView { linked: true, geometry: None });
                    }
                    if st.view(&id).is_none() {
                        return Err("That terminal is no longer open.".to_string());
                    }
                    st.selected = Some(id.clone());
                }
                nav::visit_terminal(app, &id);
                // Panel first (it anchors placement and the toast-click path
                // starts fully hidden), then the viewport beside it.
                if let Some(panel) = app.get_webview_window("main") {
                    if !panel.is_visible().unwrap_or(false) {
                        let _ = panel.show();
                    }
                }
                self.show_selected(app, true);
                self.emit(app);
                Ok(())
            }
            None => {
                self.remember_geometry(app);
                self.lock().selected = None;
                if let Some(vp) = app.get_webview_window("terminal") {
                    let _ = vp.hide();
                }
                set_link_enabled(false);
                self.emit(app);
                Ok(())
            }
        }
    }

    /// Rename a terminal, or — when `title` is empty/whitespace — reset it to the
    /// cwd's folder name (deduped against the other terminals). The empty case is
    /// the "reset to auto title" path: a dock terminal hosting a session shows the
    /// session's conversation title regardless of this field, so resetting it just
    /// restores the right fallback for once the session ends.
    pub fn rename<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        id: &str,
        title: &str,
    ) -> Result<(), String> {
        let title = title.trim();
        {
            let mut st = self.lock();
            let new_title = if title.is_empty() {
                let cwd = st
                    .terms
                    .get(id)
                    .ok_or_else(|| "That terminal is no longer open.".to_string())?
                    .info
                    .cwd
                    .clone();
                let others: Vec<String> = st
                    .terms
                    .iter()
                    .filter(|(other, _)| other.as_str() != id)
                    .map(|(_, t)| t.info.title.clone())
                    .collect();
                dedup_title(&others, &default_title(&cwd))
            } else {
                title.to_string()
            };
            let t = st
                .terms
                .get_mut(id)
                .ok_or_else(|| "That terminal is no longer open.".to_string())?;
            t.info.title = new_title;
        }
        self.emit(app);
        Ok(())
    }

    /// Replace the panel's row order with `ids`. The panel sends the whole order
    /// because a group drag moves several terminals at once. See `merge_order`
    /// for how ids that are unknown or missing are handled.
    pub fn set_order<R: Runtime>(&self, app: &AppHandle<R>, ids: &[String]) {
        {
            let mut st = self.lock();
            let next = merge_order(&st.order, ids);
            if next == st.order {
                return;
            }
            st.order = next;
        }
        self.emit(app);
    }

    pub fn payload(&self) -> TerminalsPayload {
        let st = self.lock();
        let mut terminals: Vec<TermInfo> = st
            .order
            .iter()
            .filter_map(|id| st.terms.get(id).map(|t| t.info.clone()))
            .collect();
        // Defensive: a terminal missing from `order` would otherwise vanish from
        // the panel while its shell kept running. Append any such terminal in
        // creation order rather than hiding it.
        if terminals.len() != st.terms.len() {
            let mut missing: Vec<TermInfo> = st
                .terms
                .values()
                .filter(|t| !st.order.contains(&t.info.id))
                .map(|t| t.info.clone())
                .collect();
            missing.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
            terminals.extend(missing);
        }
        let selected = st.selected.clone();
        let remote_linked = selected.as_ref().and_then(|id| st.remote_views.get(id)).map(|v| v.linked);
        TerminalsPayload { terminals, selected, remote_linked }
    }

    /// Shells still running — the quit guard's "you'd kill N terminals" count.
    pub fn live_count(&self) -> usize {
        self.lock().terms.values().filter(|t| t.info.alive).count()
    }

    /// True when the user is looking at `terminal_id` right now — it's the
    /// selection AND the viewport is visible AND foreground. Toast suppression
    /// for dock-hosted sessions hangs off this.
    ///
    /// A user who looks at it on another PC counts too.
    pub fn is_attended<R: Runtime>(&self, app: &AppHandle<R>, terminal_id: &str) -> bool {
        crate::remote::server::is_looked_at(app, terminal_id) || self.is_attended_here(app, terminal_id)
    }

    /// The key of the terminal on another PC that is on screen here, and whether
    /// the user is looking at it, as in `is_attended`.
    pub fn view_on_screen<R: Runtime>(&self, app: &AppHandle<R>) -> Option<(String, bool)> {
        let selected = self.lock().selected.clone().filter(|k| crate::remote::is_view_key(k))?;
        app.get_webview_window("terminal")?.is_visible().ok().filter(|v| *v)?;
        let attended = self.is_attended_here(app, &selected);
        Some((selected, attended))
    }

    fn is_attended_here<R: Runtime>(&self, app: &AppHandle<R>, terminal_id: &str) -> bool {
        let selected = self.lock().selected.clone();
        let Some(vp) = app.get_webview_window("terminal") else {
            return false;
        };
        let visible = vp.is_visible().unwrap_or(false);
        #[cfg(windows)]
        let foreground = vp
            .hwnd()
            .map(|h| crate::win::is_foreground(h.0 as isize))
            .unwrap_or(false);
        #[cfg(not(windows))]
        let foreground = false;
        attended(selected.as_deref(), terminal_id, visible, foreground)
    }

    /// The viewport rides with the panel: hiding the panel hides it (selection
    /// retained), showing the panel restores it if something is selected.
    pub fn sync_viewport_to_panel<R: Runtime>(&self, app: &AppHandle<R>, panel_visible: bool) {
        if panel_visible {
            if self.lock().selected.is_some() {
                // No focus steal — the user's gesture targeted the panel.
                self.show_selected(app, false);
            }
        } else {
            self.remember_geometry(app);
            if let Some(vp) = app.get_webview_window("terminal") {
                let _ = vp.hide();
            }
            set_link_enabled(false);
        }
    }

    /// Hides the viewport for the drag-from-[+] gesture, so the user can reach
    /// an Explorer window that sits behind it. The selection is kept. Returns
    /// the id of the terminal that was showing, which `restore_after_drag`
    /// takes, or `None` if the viewport was hidden or minimized.
    pub fn hide_for_drag<R: Runtime>(&self, app: &AppHandle<R>) -> Option<String> {
        let vp = app.get_webview_window("terminal")?;
        // A minimized window still counts as visible to Windows, but it
        // covers nothing, so there is nothing to hide.
        if !vp.is_visible().unwrap_or(false) || vp.is_minimized().unwrap_or(false) {
            return None;
        }
        let id = self.lock().selected.clone()?;
        // Recorded now, because `current_geometry` reads nothing from a hidden
        // viewport. A later `select` of this terminal places it from here.
        self.remember_geometry(app);
        let _ = vp.hide();
        set_link_enabled(false);
        Some(id)
    }

    /// Shows the viewport again after a drag-from-[+] that created no
    /// terminal. `id` is what `hide_for_drag` returned.
    ///
    /// The window is shown as it is, without the placement `show_selected`
    /// runs. The mouse button was held for the whole drag, so neither window
    /// can have moved, and placing it again would un-maximize a maximized
    /// viewport. Showing the window activates it, so focus goes back to the
    /// panel, where the gesture started.
    ///
    /// It does nothing if the panel is hidden, because the viewport only shows
    /// beside a visible panel. It also does nothing if the selection changed
    /// during the drag. A closed terminal clears the selection, and a new
    /// selection has already shown its own viewport.
    pub fn restore_after_drag<R: Runtime>(&self, app: &AppHandle<R>, id: &str) {
        let (Some(panel), Some(vp)) = (
            app.get_webview_window("main"),
            app.get_webview_window("terminal"),
        ) else {
            return;
        };
        if !panel.is_visible().unwrap_or(false) {
            return;
        }
        let linked = {
            let mut st = self.lock();
            if st.selected.as_deref() != Some(id) {
                return;
            }
            match st.view(id) {
                Some((linked, _)) => *linked,
                None => return,
            }
        };
        let _ = vp.show();
        set_link_enabled(linked);
        let _ = panel.set_focus();
    }

    /// Link or unlink the viewport and the panel for terminal `id`. Neither
    /// window moves: turning the link on adopts the offset they have now.
    pub fn set_linked<R: Runtime>(&self, app: &AppHandle<R>, id: &str, linked: bool) -> Result<(), String> {
        let is_selected = {
            let mut st = self.lock();
            let (flag, _) = st.view(id).ok_or_else(|| "That terminal is no longer open.".to_string())?;
            *flag = linked;
            st.selected.as_deref() == Some(id)
        };
        if is_selected {
            self.remember_geometry(app);
            let shown = app
                .get_webview_window("terminal")
                .and_then(|vp| vp.is_visible().ok())
                .unwrap_or(false);
            set_link_enabled(linked && shown);
        }
        logging::log(&format!("TERM link id={id} linked={linked}"));
        self.emit(app);
        Ok(())
    }

    /// Records the current visible rects of the viewport and the panel for the
    /// selected terminal, so the next show puts the viewport back there. Does
    /// nothing while the viewport is hidden, because its rect then belongs to
    /// no terminal. `win::link_drag` calls this when a move or resize of
    /// either window ends.
    pub fn remember_geometry<R: Runtime>(&self, app: &AppHandle<R>) {
        let Some(mem) = current_geometry(app) else {
            return;
        };
        {
            let mut st = self.lock();
            if let Some(id) = st.selected.clone() {
                if let Some((_, geometry)) = st.view(&id) {
                    *geometry = Some(mem);
                }
            }
        }
        self.sync_meta();
    }

    /// Applies the saved default layout to every terminal and to the viewport.
    ///
    /// Each terminal's remembered geometry becomes the default, and each
    /// terminal is linked again, so the viewport keeps the default offset when
    /// the panel is dragged later. `panel_at` is the visible rect the panel was
    /// just moved to, as `layout::reset` read it back. With `None`, placement
    /// reads the panel's rect itself. The viewport is shown only if the panel
    /// is visible and a terminal is selected.
    pub fn apply_layout<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        layout: &crate::settings::DefaultLayout,
        panel_at: Option<placement::Rect>,
    ) {
        let any_selected = self.set_all_geometry(layout);
        let panel_visible = app
            .get_webview_window("main")
            .and_then(|p| p.is_visible().ok())
            .unwrap_or(false);
        if any_selected && panel_visible {
            self.show_selected_at(app, false, panel_at);
        }
        logging::log("TERM default layout applied to every terminal");
        self.emit(app);
    }

    /// Gives every terminal `layout` as its remembered geometry and links it
    /// to the panel, without moving either window. For when the windows are
    /// already at `layout`, as they are right after `layout::save_default`
    /// measured it. Placing the viewport again through `show_selected_at`
    /// could move it, because `placement::follow` flips the viewport to the
    /// panel's other side when the saved rect overflows the work area of the
    /// panel's monitor, such as a viewport on a second monitor.
    pub fn adopt_layout<R: Runtime>(&self, app: &AppHandle<R>, layout: &crate::settings::DefaultLayout) {
        self.set_all_geometry(layout);
        let shown = app
            .get_webview_window("terminal")
            .and_then(|vp| vp.is_visible().ok())
            .unwrap_or(false);
        set_link_enabled(shown);
        logging::log("TERM default layout adopted by every terminal");
        self.emit(app);
    }

    /// Sets every terminal's remembered geometry to `layout` and links it.
    /// Returns whether a terminal is selected.
    fn set_all_geometry(&self, layout: &crate::settings::DefaultLayout) -> bool {
        let mem = ViewportMemory { vp: layout.terminal, panel: layout.panel };
        let mut st = self.lock();
        for t in st.terms.values_mut() {
            t.geometry = Some(mem);
            t.info.linked = true;
        }
        for v in st.remote_views.values_mut() {
            *v = RemoteView { linked: true, geometry: Some(mem) };
        }
        st.selected.is_some()
    }

    /// Shows the viewport for the selected terminal, placed from that
    /// terminal's link flag and remembered geometry, and records where it went.
    fn show_selected<R: Runtime>(&self, app: &AppHandle<R>, focus: bool) {
        self.show_selected_at(app, focus, None);
    }

    /// `show_selected`, with `panel_at` as the panel's visible rect instead of
    /// its current one when it is `Some`. A terminal with no remembered
    /// geometry uses the saved default layout, if there is one. The default
    /// is always placed relative to the panel, even for an unlinked terminal,
    /// because its viewport rect only makes sense beside the panel it was
    /// saved with.
    fn show_selected_at<R: Runtime>(&self, app: &AppHandle<R>, focus: bool, panel_at: Option<placement::Rect>) {
        let (id, linked, memory) = {
            let mut st = self.lock();
            let Some(id) = st.selected.clone() else {
                return;
            };
            let Some((linked, geometry)) = st.view(&id) else {
                return;
            };
            (id, *linked, *geometry)
        };
        // Read after the terminal lock is released, so the two locks are never
        // held together.
        let (memory, place_linked) = match memory {
            Some(m) => (Some(m), linked),
            None => {
                let default = crate::settings::read(app)
                    .default_layout
                    .map(|l| ViewportMemory { vp: l.terminal, panel: l.panel });
                (default, true)
            }
        };
        let placed = show_viewport(app, focus, place_linked, memory, panel_at);
        set_link_enabled(linked);
        if let Some(mem) = placed {
            if let Some((_, geometry)) = self.lock().view(&id) {
                *geometry = Some(mem);
            }
            self.sync_meta();
        }
    }

    fn emit<R: Runtime>(&self, app: &AppHandle<R>) {
        self.sync_meta();
        let _ = app.emit("terminals-update", self.payload());
        crate::remote::server::terminals_changed(app);
    }

    /// Sends each terminal's current `TermMeta` to its host, if it changed
    /// since the last send. Runs after every change the dock shows, so a UI
    /// that restarts at any moment gets the state back through `reattach`.
    fn sync_meta(&self) {
        let mut st = self.lock();
        let selected = st.selected.clone();
        let order = st.order.clone();
        for (id, t) in st.terms.iter_mut() {
            let pos = order.iter().position(|o| o == id).unwrap_or(order.len());
            let meta = TermMeta::of(t, pos, selected.as_deref() == Some(id.as_str()));
            let value = serde_json::to_value(&meta).unwrap_or_default();
            if t.sent_meta.as_ref() != Some(&value) {
                t.host.set_meta(id, value.clone());
                t.sent_meta = Some(value);
            }
        }
    }
}

/// Pure core of `is_attended`, factored for tests.
fn attended(selected: Option<&str>, tid: &str, visible: bool, foreground: bool) -> bool {
    selected == Some(tid) && visible && foreground
}

/// Places the viewport and shows it, then returns the visible rects it placed
/// the viewport at and found the panel at. `None` means placement failed and
/// the viewport was shown wherever it was.
///
/// `memory` is the selected terminal's remembered geometry. Without it, the
/// viewport snaps flush beside the panel on the roomier side. With it, a linked
/// terminal gets its remembered offset from the panel's current position, and
/// moves to the panel's other side if that offset would leave the monitor. An
/// unlinked terminal goes back to its remembered rect unchanged while that rect
/// lies on one monitor. A rect that sticks out of its monitor is pulled into
/// that monitor's work area (`placement::reopen_rect`).
///
/// `panel_at`, when given, is used as the panel's visible rect instead of the
/// panel's current one, and its monitor's work area is used for placement.
fn show_viewport<R: Runtime>(
    app: &AppHandle<R>,
    focus: bool,
    linked: bool,
    memory: Option<ViewportMemory>,
    panel_at: Option<placement::Rect>,
) -> Option<ViewportMemory> {
    let (Some(panel), Some(vp)) = (
        app.get_webview_window("main"),
        app.get_webview_window("terminal"),
    ) else {
        return None;
    };
    #[cfg(windows)]
    let placed = (|| {
        use placement::Rect;
        let (vp_outer, vp_vis) = window_rects(&vp)?;
        let inner = vp.inner_size().ok()?;
        let inner = (inner.width as i32, inner.height as i32);
        let (panel_vis, (wx, wy, ww, wh)) = match panel_at {
            Some(r) => (r, crate::win::monitor::work_area_of_rect(r.x, r.y, r.w, r.h)?),
            None => {
                let (_, vis) = window_rects(&panel)?;
                let hwnd = panel.hwnd().ok()?.0 as isize;
                (vis, crate::win::monitor::work_area_of(hwnd)?)
            }
        };
        let work = Rect { x: wx, y: wy, w: ww, h: wh };
        // All placement math runs on visible rects, and `to_window_coords`
        // adds the frame back. Mixing outer and inner sizes made the viewport
        // creep wider on every switch and stand 13 px taller than the panel.
        let target = match memory {
            Some(m) if linked => {
                let rel = placement::relation_of(m.panel, m.vp);
                placement::follow(panel_vis, rel, (m.vp.w, m.vp.h), work).0
            }
            Some(m) => {
                let ((mx, my, mw, mh), (wx, wy, ww, wh)) =
                    crate::win::monitor::monitor_of_rect(m.vp.x, m.vp.y, m.vp.w, m.vp.h)?;
                let monitor = Rect { x: mx, y: my, w: mw, h: mh };
                placement::reopen_rect(m.vp, monitor, Rect { x: wx, y: wy, w: ww, h: wh })
            }
            // Keep the viewport's current width, which the window-state
            // plugin persists across launches.
            None => placement::place_viewport(panel_vis, work, vp_vis.w, GAP),
        };
        let (x, y, w, h) = placement::to_window_coords(target, vp_vis, vp_outer, inner);
        // Moving onto a monitor with a different DPI makes Windows rescale the
        // window, so the size must be set again even when it looks unchanged.
        let vp_hwnd = vp.hwnd().ok()?.0 as isize;
        let changes_monitor = crate::win::monitor::work_area_of(vp_hwnd)
            != crate::win::monitor::work_area_of_rect(target.x, target.y, target.w, target.h);
        let _ = vp.set_position(tauri::PhysicalPosition::new(x, y));
        // Otherwise only resize when the size actually changes — a redundant
        // set_size fires a resize event → xterm fit() → term_resize reflow for
        // no reason on a plain switch.
        if changes_monitor || (w, h) != inner {
            let _ = vp.set_size(tauri::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32));
        }
        Some(ViewportMemory { vp: target, panel: panel_vis })
    })();
    #[cfg(not(windows))]
    let placed = {
        let _ = (&panel, linked, memory, panel_at);
        None
    };
    let _ = vp.show();
    if focus {
        let _ = vp.set_focus();
    }
    placed
}

/// Outer rect of a window, and its visible rect (DWM extended frame bounds),
/// falling back to the outer rect if the DWM query fails.
#[cfg(windows)]
pub(crate) fn window_rects<R: Runtime>(w: &tauri::WebviewWindow<R>) -> Option<(placement::Rect, placement::Rect)> {
    let pos = w.outer_position().ok()?;
    let size = w.outer_size().ok()?;
    let outer = placement::Rect { x: pos.x, y: pos.y, w: size.width as i32, h: size.height as i32 };
    let hwnd = w.hwnd().ok()?.0 as isize;
    let visible = crate::win::monitor::visible_bounds_of(hwnd)
        .map(|(x, y, w, h)| placement::Rect { x, y, w, h })
        .unwrap_or(outer);
    Some((outer, visible))
}

/// The panel and viewport rects right now, in the form the default layout is
/// saved in. `None` under the same conditions as `current_geometry`, which in
/// practice means no terminal viewport is open.
pub fn current_layout<R: Runtime>(app: &AppHandle<R>) -> Option<crate::settings::DefaultLayout> {
    current_geometry(app).map(|m| crate::settings::DefaultLayout { panel: m.panel, terminal: m.vp })
}

/// The visible rects of the viewport and the panel right now. `None` unless
/// both windows are shown and neither is minimized or maximized, because only
/// then do the rects describe where the user placed the windows. When the
/// tray hides the dock, the panel is already hidden by the time this runs, and
/// a hidden window's frame bounds may not match what was on screen.
fn current_geometry<R: Runtime>(app: &AppHandle<R>) -> Option<ViewportMemory> {
    let vp = app.get_webview_window("terminal")?;
    let panel = app.get_webview_window("main")?;
    let normal = |w: &tauri::WebviewWindow<R>| {
        w.is_visible().unwrap_or(false)
            && !w.is_minimized().unwrap_or(true)
            && !w.is_maximized().unwrap_or(true)
    };
    if !normal(&vp) || !normal(&panel) {
        return None;
    }
    #[cfg(windows)]
    {
        let (_, vp) = window_rects(&vp)?;
        let (_, panel) = window_rects(&panel)?;
        Some(ViewportMemory { vp, panel })
    }
    #[cfg(not(windows))]
    None
}

/// Turns linked dragging on or off (`win::link_drag`). It should be on exactly
/// while the viewport is shown for a linked terminal.
fn set_link_enabled(on: bool) {
    #[cfg(windows)]
    crate::win::link_drag::set_enabled(on);
    #[cfg(not(windows))]
    let _ = on;
}

/// The line `create` types into a fresh shell, without the trailing `\r`, or
/// `None` for a bare shell.
///
/// A resume id is used only when it is well-formed AND its conversation still
/// exists on disk. The id is typed verbatim into a live shell, so the char guard
/// (Claude's session_ids are UUIDs) closes off injection; the transcript check
/// means a cleaned-up conversation degrades to a fresh `claude` instead of a
/// `--resume` that errors in the shell.
fn startup_line<R: Runtime>(app: &AppHandle<R>, cwd: &str, startup: &Startup<'_>) -> Option<String> {
    match startup {
        Startup::Shell => None,
        Startup::Claude { resume } => {
            let resume = resume.filter(|&id| {
                !id.is_empty()
                    && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                    && resume_transcript_exists(app, cwd, id)
            });
            Some(match resume {
                Some(id) => format!("claude --resume {id}"),
                None => "claude".to_string(),
            })
        }
        Startup::Command(line) => {
            let line = line.trim();
            (!line.is_empty()).then(|| line.to_string())
        }
    }
}

/// Whether `line` is safe to type into a shell as one command. It must hold no
/// control character: CR or LF would run part of it early, ESC would start an
/// escape sequence, and the PowerShell line editor (PSReadLine) treats tab as
/// completion. Returns the reason on failure; the control API reports it as
/// `invalid_request`.
pub(crate) fn check_command_line(line: &str) -> Result<(), String> {
    match line.chars().find(|c| c.is_control()) {
        Some(c) => Err(format!(
            "The command must be a single line with no control characters (found U+{:04X}).",
            c as u32
        )),
        None => Ok(()),
    }
}

fn forget_old_keys(keys: &mut Vec<(String, i64)>, now: i64) {
    keys.retain(|(_, at)| now.saturating_sub(*at) < CLOSED_KEY_KEPT_MS);
}

/// Whether a program may give these environment variables to a new terminal. The
/// error says why not. It never contains a value, because a value can be secret.
pub(crate) fn check_env(env: &[(String, String)]) -> Result<(), String> {
    if env.iter().map(|(k, v)| k.chars().count() + v.chars().count()).sum::<usize>() > MAX_ENV {
        return Err(format!("The environment variables have more than {MAX_ENV} characters together."));
    }
    for (i, (name, value)) in env.iter().enumerate() {
        if name.is_empty() || name.contains('=') || name.chars().any(char::is_control) {
            return Err(format!("{name:?} can't be the name of an environment variable."));
        }
        if value.contains('\0') {
            return Err(format!("The value of {name} contains a NUL character."));
        }
        if name.to_ascii_uppercase().starts_with("CLAUDE_DOCK_") {
            return Err(format!("{name} is set by Claude Dock itself."));
        }
        // Windows compares the names without case.
        if env[..i].iter().any(|(other, _)| other.eq_ignore_ascii_case(name)) {
            return Err(format!("The environment variable {name} is given twice."));
        }
    }
    Ok(())
}

/// Filename of the control-API command-line client, built beside the app exe.
pub(crate) const CTL_EXE: &str = "claude-dock-ctl.exe";

/// Full path of `claude-dock-ctl.exe`, if it exists: beside the running exe in
/// a build folder, or in the install root's `bin` folder for an installed dock
/// (see `upgrade::helper_exe`).
fn ctl_path() -> Option<PathBuf> {
    crate::upgrade::helper_exe(CTL_EXE).filter(|p| p.is_file())
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_id(ts: i64) -> String {
    format!("t{ts}-{}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Does a Claude transcript exist for `session_id` run in `cwd`? Gates the
/// `--resume` launch in `create`: a vanished conversation falls back to a fresh
/// `claude`. Resolves `~/.claude/projects` and defers the encoding + scan to the
/// watcher's resolver (its `encode_cwd` is the tested source of truth). A failed
/// home-dir lookup reads as "absent", which is the safe degrade.
fn resume_transcript_exists<R: Runtime>(app: &AppHandle<R>, cwd: &str, session_id: &str) -> bool {
    let Some(claude_dir) = crate::paths::claude_dir(app) else {
        return false;
    };
    let projects = claude_dir.join("projects");
    crate::watcher::jsonl_infer::transcript_exists(&projects, session_id, cwd)
}

/// PowerShell 7 if it's on PATH, else Windows PowerShell — the shells this
/// user's sessions already run under. Shared with the hidden usage-refresh
/// session (`crate::refresh`), which spawns the same shell.
pub(crate) fn detect_shell() -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    if find_in_path(&path, "pwsh.exe").is_some() {
        "pwsh.exe".to_string()
    } else {
        "powershell.exe".to_string()
    }
}

/// Variables Claude Code sets for one running session, which every process that
/// session starts inherits. ClaudeDock inherits them too when it is itself
/// started from inside a Claude session, for example by running `dev.bat` or
/// `build-and-run.bat` from one. A `claude` started in a dock shell would then
/// take itself for that session's child: `CLAUDE_CODE_CHILD_SESSION` turns its
/// transcript saving off, so it writes no session file and the watcher never
/// sees it. The messaging pair would also hand every dock shell the parent's
/// private pipe and token. User configuration such as `CLAUDE_CONFIG_DIR` or a
/// provider setting is not listed, so it still reaches the shell.
pub(crate) const PARENT_SESSION_VARS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_PID",
    "AI_AGENT",
];

/// Remove `PARENT_SESSION_VARS` from a shell's environment before it spawns,
/// so a `claude` started in it is an independent session. Used by the hidden
/// usage-refresh session (`crate::refresh`), which starts `claude` in its own
/// pseudo-terminal. Dock terminals get the same rule through `shell_env`.
pub(crate) fn clear_parent_session_env(cmd: &mut CommandBuilder) {
    for var in PARENT_SESSION_VARS {
        cmd.env_remove(var);
    }
}

/// The whole environment for dock terminal `id`'s shell. The PTY host adds
/// nothing to it, so every rule about a dock shell's environment lives here.
/// It is this process's environment without `PARENT_SESSION_VARS`, plus the
/// dock's own variables, which are documented in docs/terminal-api.md.
/// `given` comes from the program that opens the terminal, and wins.
/// Windows compares variable names without case, and so does this function.
fn shell_env(id: &str, given: Vec<(String, String)>) -> Vec<(String, String)> {
    let base = std::env::vars_os()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()));
    let mut extra: Vec<(String, String)> = vec![
        // Tell Claude Code (and anything else using the supports-hyperlinks
        // check) that this terminal renders OSC 8 hyperlinks. Without it, a dock
        // launched from Explorer has no TERM_PROGRAM or WT_SESSION, so Claude
        // prints URLs as plain text. Its renderer then breaks a long URL across
        // rows with real line breaks, and only the first row is clickable. An
        // OSC 8 link carries the whole URL however it wraps. XtermPane opens it.
        ("FORCE_HYPERLINK".into(), "1".into()),
        // The control API's handle for this terminal, so a script or session
        // running inside it can close or report its own terminal.
        ("CLAUDE_DOCK_TERMINAL_ID".into(), id.to_string()),
    ];
    // The control CLI's full path, so scripts inside a dock terminal can find
    // it without PATH. Only set when the exe really sits beside ours.
    if let Some(ctl) = ctl_path() {
        extra.push(("CLAUDE_DOCK_CTL".into(), ctl.to_string_lossy().into_owned()));
    }
    // The pipe this dock serves, so a script that speaks the raw protocol
    // reaches this dock. A debug build serves a different pipe from the
    // release build.
    #[cfg(windows)]
    extra.push(("CLAUDE_DOCK_PIPE".into(), crate::ipc::PIPE_NAME.to_string()));
    extra.retain(|(k, _)| !given.iter().any(|(g, _)| g.eq_ignore_ascii_case(k)));
    extra.extend(given);
    build_env(base, extra)
}

/// `base` without `PARENT_SESSION_VARS` and without any variable `extra` sets,
/// followed by `extra`. Names are compared without case. Pure, for tests.
fn build_env(
    base: impl Iterator<Item = (String, String)>,
    extra: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let dropped = |k: &str| {
        PARENT_SESSION_VARS.iter().any(|v| v.eq_ignore_ascii_case(k))
            || extra.iter().any(|(e, _)| e.eq_ignore_ascii_case(k))
    };
    let mut env: Vec<(String, String)> = base.filter(|(k, _)| !dropped(k)).collect();
    env.extend(extra);
    env
}

pub(crate) fn find_in_path(path_var: &str, exe: &str) -> Option<PathBuf> {
    path_var
        .split(';')
        .filter(|p| !p.trim().is_empty())
        .map(|p| Path::new(p.trim()).join(exe))
        .find(|c| c.is_file())
}

/// Launch a standalone OS terminal in `cwd`, optionally auto-running
/// `claude --resume <id>` — the survivor end of a "promote to full terminal".
///
/// Prefers Windows Terminal (`wt.exe`); falls back to the detected shell in its
/// own new console window. `-NoExit` keeps the shell open after `claude` exits,
/// matching a dock terminal (where the shell outlives the session). The spawned
/// process is deliberately NOT tracked or reaped: it must outlive ClaudeDock,
/// which is the whole point — Windows doesn't kill children on parent exit, and
/// we never put it in a kill-on-close job, so it persists on its own.
#[cfg(windows)]
fn spawn_standalone_terminal(cwd: &str, resume: Option<&str>) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    /// Give the fallback shell its own console window (and detach it from our
    /// GUI process, which has no console of its own to share).
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

    let shell = detect_shell();
    let path = std::env::var("PATH").unwrap_or_default();
    let command = resume.map(|id| format!("claude --resume {id}"));

    let mut cmd = if let Some(wt) = find_in_path(&path, "wt.exe") {
        // wt.exe -d <cwd> <shell> -NoLogo -NoExit [-Command "claude --resume <id>"]
        let mut c = Command::new(wt);
        c.arg("-d").arg(cwd).arg(&shell).arg("-NoLogo").arg("-NoExit");
        c
    } else {
        // Fallback: the shell in its own console window, started in `cwd`.
        let mut c = Command::new(&shell);
        c.current_dir(cwd)
            .creation_flags(CREATE_NEW_CONSOLE)
            .arg("-NoLogo")
            .arg("-NoExit");
        c
    };
    if let Some(command) = command {
        cmd.arg("-Command").arg(command);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't open a standalone terminal: {e}"))
}

/// Normalize a folder path for ConPTY/CommandBuilder: backslashes, no trailing
/// separator (drive roots like `C:\` keep theirs), and it must exist. A *file*
/// path resolves to its parent folder — so dropping a file from Explorer opens
/// a terminal beside it. No `canonicalize` — its `\\?\` prefix confuses shells.
pub(crate) fn normalize_cwd(cwd: &str) -> Result<String, String> {
    let mut s = cwd.trim().replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    if s.is_empty() {
        return Err("No folder given.".to_string());
    }
    if Path::new(&s).is_file() {
        match Path::new(&s).parent() {
            Some(parent) => s = parent.to_string_lossy().into_owned(),
            None => return Err(format!("Not a folder: {s}")),
        }
    }
    if !Path::new(&s).is_dir() {
        return Err(format!("Not a folder: {s}"));
    }
    Ok(s)
}

/// Make `want` unique among `existing` titles by suffixing " (2)", " (3)", … —
/// two same-folder terminals (the user's stated pattern) stay tellable apart.
fn dedup_title(existing: &[String], want: &str) -> String {
    if !existing.iter().any(|t| t == want) {
        return want.to_string();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{want} ({n})");
        if !existing.iter().any(|t| t == &candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// The cwd's folder name — the default terminal title.
fn default_title(cwd: &str) -> String {
    cwd.rsplit(['\\', '/'])
        .find(|s| !s.is_empty())
        .unwrap_or(cwd)
        .to_string()
}

/// The new row order from `current` and the order the panel asked for. Ids in
/// `requested` that are open keep the requested order; unknown or repeated ids
/// are dropped. Open terminals the request left out, such as one created while
/// a drag was running, are appended in their current relative order, so a
/// stale request can never hide a terminal.
fn merge_order(current: &[String], requested: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(current.len());
    for id in requested {
        if current.contains(id) && !out.contains(id) {
            out.push(id.clone());
        }
    }
    for id in current {
        if !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- merge_order --------------------------------------------------------

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn merge_order_takes_a_full_permutation() {
        let got = merge_order(&ids(&["a", "b", "c"]), &ids(&["c", "a", "b"]));
        assert_eq!(got, ids(&["c", "a", "b"]));
    }

    #[test]
    fn merge_order_drops_unknown_and_repeated_ids() {
        let got = merge_order(&ids(&["a", "b"]), &ids(&["b", "gone", "b", "a"]));
        assert_eq!(got, ids(&["b", "a"]));
    }

    #[test]
    fn merge_order_appends_terminals_the_request_left_out() {
        let got = merge_order(&ids(&["a", "b", "new1", "new2"]), &ids(&["b", "a"]));
        assert_eq!(got, ids(&["b", "a", "new1", "new2"]));
    }

    // -- attended (toast-suppression core) -----------------------------------

    #[test]
    fn attended_requires_selection_visibility_and_foreground() {
        assert!(attended(Some("t1"), "t1", true, true));
        assert!(!attended(Some("t1"), "t1", true, false)); // viewport behind
        assert!(!attended(Some("t1"), "t1", false, true)); // hidden
        assert!(!attended(Some("t2"), "t1", true, true)); // other terminal shown
        assert!(!attended(None, "t1", true, true)); // nothing selected
    }

    // -- path helpers ---------------------------------------------------------

    #[test]
    fn normalize_cwd_backslashes_and_strips_trailing_separators() {
        let dir = std::env::temp_dir().join("claudedock-term-test-dir");
        std::fs::create_dir_all(&dir).unwrap();
        let fwd = dir.to_string_lossy().replace('\\', "/") + "//";
        let got = normalize_cwd(&fwd).unwrap();
        assert!(!got.contains('/'));
        assert!(!got.ends_with('\\'));
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn normalize_cwd_rejects_missing_and_empty_paths() {
        assert!(normalize_cwd("").is_err());
        assert!(normalize_cwd("Q:\\definitely\\not\\a\\real\\dir").is_err());
    }

    #[test]
    fn normalize_cwd_resolves_a_dropped_file_to_its_folder() {
        let dir = std::env::temp_dir().join("claudedock-term-test-filedrop");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, b"x").unwrap();
        let got = normalize_cwd(&file.to_string_lossy()).unwrap();
        assert_eq!(got, dir.to_string_lossy().replace('/', "\\"));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn dedup_title_suffixes_only_on_collision() {
        let none: Vec<String> = vec![];
        assert_eq!(dedup_title(&none, "WebApp"), "WebApp");
        let one = vec!["WebApp".to_string()];
        assert_eq!(dedup_title(&one, "WebApp"), "WebApp (2)");
        let two = vec!["WebApp".to_string(), "WebApp (2)".to_string()];
        assert_eq!(dedup_title(&two, "WebApp"), "WebApp (3)");
        assert_eq!(dedup_title(&two, "Other"), "Other");
    }

    #[test]
    fn find_in_path_locates_an_exe_and_ignores_empty_entries() {
        let dir = std::env::temp_dir().join("claudedock-term-test-path");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("fake-shell.exe");
        std::fs::write(&exe, b"").unwrap();
        let path_var = format!(";;C:\\nope;{}", dir.display());
        assert_eq!(find_in_path(&path_var, "fake-shell.exe"), Some(exe.clone()));
        assert!(find_in_path(&path_var, "other.exe").is_none());
        let _ = std::fs::remove_file(&exe);
        let _ = std::fs::remove_dir(&dir);
    }

    // -- control-API command lines ---------------------------------------------

    #[test]
    fn check_command_line_rejects_control_characters() {
        assert!(check_command_line(r".\start-agent.ps1 -Task 3 'quoted'").is_ok());
        assert!(check_command_line("").is_ok());
        for bad in ["a\rb", "a\nb", "a\tb", "a\x1b[2Jb", "a\u{7f}b"] {
            assert!(check_command_line(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn clear_parent_session_env_keeps_user_configuration() {
        let mut cmd = CommandBuilder::new("pwsh.exe");
        cmd.env("CLAUDE_CODE_CHILD_SESSION", "1");
        cmd.env("CLAUDE_CODE_MESSAGING_TOKEN", "secret");
        cmd.env("CLAUDECODE", "1");
        cmd.env("CLAUDE_CONFIG_DIR", r"D:\ClaudeConfig");
        cmd.env("CLAUDE_CODE_USE_BEDROCK", "1");
        clear_parent_session_env(&mut cmd);
        assert!(cmd.get_env("CLAUDE_CODE_CHILD_SESSION").is_none());
        assert!(cmd.get_env("CLAUDE_CODE_MESSAGING_TOKEN").is_none());
        assert!(cmd.get_env("CLAUDECODE").is_none());
        assert!(cmd.get_env("CLAUDE_CONFIG_DIR").is_some());
        assert!(cmd.get_env("CLAUDE_CODE_USE_BEDROCK").is_some());
    }

    // -- shell environment ------------------------------------------------------

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn build_env_drops_session_vars_and_overridden_names_without_case() {
        let base = pairs(&[
            ("Path", r"C:\bin"),
            ("claudecode", "1"),
            ("CLAUDE_CODE_SESSION_ID", "abc"),
            ("force_hyperlink", "0"),
            ("CLAUDE_CONFIG_DIR", r"D:\ClaudeConfig"),
        ]);
        let extra = pairs(&[("FORCE_HYPERLINK", "1"), ("CLAUDE_DOCK_TERMINAL_ID", "t1-0")]);
        let env = build_env(base.into_iter(), extra);
        assert_eq!(
            env,
            pairs(&[
                ("Path", r"C:\bin"),
                ("CLAUDE_CONFIG_DIR", r"D:\ClaudeConfig"),
                ("FORCE_HYPERLINK", "1"),
                ("CLAUDE_DOCK_TERMINAL_ID", "t1-0"),
            ])
        );
    }

    #[test]
    fn a_programs_variables_replace_the_docks_and_bad_ones_are_refused() {
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        let env = shell_env("t1", vec![pair("force_hyperlink", "0"), pair("MY_TASK", "3")]);
        let of = |name: &str| env.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
        assert_eq!((of("FORCE_HYPERLINK"), of("MY_TASK")), (vec!["0"], vec!["3"]));
        assert!(check_env(&[pair("A", "x=y"), pair("B", "")]).is_ok());
        for bad in [vec![pair("", "x")], vec![pair("A=B", "x")], vec![pair("Claude_Dock_Pipe", "x")], vec![pair("A", "1"), pair("a", "2")], vec![pair("A", "\0")], vec![pair("A", &"x".repeat(MAX_ENV))]] {
            assert!(check_env(&bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn keys_of_closed_terminals_are_forgotten_after_a_day() {
        let mut keys = vec![("old".to_string(), 0), ("new".to_string(), 10)];
        forget_old_keys(&mut keys, CLOSED_KEY_KEPT_MS + 5);
        assert_eq!(keys, vec![("new".to_string(), 10)]);
    }

    // -- meta stored on the PTY host ---------------------------------------------

    #[test]
    fn term_meta_round_trips_and_tolerates_missing_fields() {
        let meta = TermMeta {
            cwd: r"C:\Projects\ClaudeDock".into(),
            title: "ClaudeDock (2)".into(),
            repo_root: Some(r"C:\Projects\ClaudeDock".into()),
            created_at: 1_700_000_000_000,
            linked: false,
            geometry: Some([[10, 20, 800, 600], [0, 0, 300, 900]]),
            order: 3,
            selected: true,
            tool: Some(ToolMark { key: Some("job-7".into()) }),
        };
        let back: TermMeta = serde_json::from_value(serde_json::to_value(&meta).unwrap()).unwrap();
        assert_eq!(back, meta);
        let g = back.geometry().unwrap();
        assert_eq!((g.vp.x, g.vp.w, g.panel.h), (10, 800, 900));

        // Meta from a host whose UI died before it wrote any, or from a later
        // UI that added fields, still loads.
        let empty: TermMeta = serde_json::from_value(serde_json::Value::Null).unwrap_or_default();
        assert_eq!(empty, TermMeta::default());
        let newer: TermMeta =
            serde_json::from_value(serde_json::json!({"title": "x", "added_later": 1})).unwrap();
        assert_eq!(newer.title, "x");
    }

    #[test]
    fn default_title_is_the_leaf_folder() {
        assert_eq!(default_title("C:\\Projects\\ClaudeDock"), "ClaudeDock");
        assert_eq!(default_title("C:\\"), "C:");
    }
}
