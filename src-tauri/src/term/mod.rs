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
// Shape: `TermManager` (managed state) owns every live PTY. Per terminal:
//   - a reader thread pumps PTY output into a bounded replay ring and, when the
//     viewport has attached a Channel, streams the same bytes to xterm.js;
//   - a waiter thread blocks on the shell child's exit for instant, poll-free
//     death detection (the scrollback stays visible; the row reads "exited").
// `ShellPids` is a tiny shared pid→terminal-id map (same pattern as
// `state::SessionRegistry`): the watcher reads it at session discovery to tag
// sessions running inside dock terminals, without ever touching the manager's
// lock. PIDs leave the map the moment the shell is reaped, so a recycled PID
// can never mis-associate.
//
// Lock discipline: PTY spawn/teardown happen OUTSIDE the `TermState` lock;
// `TermIo` (ring + channel) and `ShellPids` are leaf locks. Replay-then-live
// ordering on attach is guaranteed by doing both under the `TermIo` lock the
// reader also takes.
//
// One event, whole payload: every mutation emits `terminals-update` with the
// full list + current selection (mirroring the `sessions-update` philosophy);
// `term_list` seeds the same shape. Selection lives here in Rust so it
// survives webview reloads.

pub mod dsr;
pub mod placement;

use crate::logging;
use dsr::DsrScanner;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Visual gutter between the panel and the viewport, physical px.
const GAP: i32 = 8;
/// Replay ring capacity per terminal — enough to redraw a reloaded viewport's
/// scrollback without holding unbounded history in Rust. This is also all the
/// history a terminal has when it is FIRST looked at: the pane builds xterm
/// lazily on first selection, so anything that ran before that exists only
/// here. Real terminal output carries colour escapes, so 256 KB was only a few
/// hundred lines — far short of the pane's own scrollback.
const RING_CAP: usize = 4 * 1024 * 1024;
/// How far into the ring to look for a `\n` after an overflow trim, so replay
/// rarely starts mid-line / mid-escape-sequence.
const TRIM_SCAN: usize = 4 * 1024;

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
    /// The repo `cwd` sits in, resolved once at creation because the cwd never
    /// changes. The panel groups terminals under it, the same way it groups
    /// sessions. `None` when no `.git` exists above the folder; the panel then
    /// groups by the folder itself.
    pub repo_root: Option<String>,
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
    pub selected: Option<String>,
}

/// Bounded byte ring holding the most recent PTY output for attach-time replay
/// (viewport reloads, HMR, late first selection).
struct RingBuf {
    buf: VecDeque<u8>,
}

impl RingBuf {
    fn new() -> Self {
        RingBuf { buf: VecDeque::new() }
    }

    fn append(&mut self, chunk: &[u8]) {
        if chunk.len() >= RING_CAP {
            self.buf.clear();
            self.buf.extend(&chunk[chunk.len() - RING_CAP..]);
            self.trim_to_line();
            return;
        }
        self.buf.extend(chunk);
        if self.buf.len() > RING_CAP {
            let excess = self.buf.len() - RING_CAP;
            self.buf.drain(..excess);
            self.trim_to_line();
        }
    }

    /// Drop the (now partial) first line so a replay starts at a line boundary.
    /// Bounded scan: if no newline appears within `TRIM_SCAN`, keep as-is — a
    /// mid-sequence start is self-correcting once the app redraws.
    fn trim_to_line(&mut self) {
        if let Some(pos) = self.buf.iter().take(TRIM_SCAN).position(|&b| b == b'\n') {
            self.buf.drain(..=pos);
        }
    }

    fn snapshot(&self) -> Vec<u8> {
        self.buf.iter().copied().collect()
    }
}

/// Reader-thread ↔ attach shared state. Lock order: leaf (never taken while
/// holding `TermState`... except via the `io.clone()` handle *after* releasing).
/// The reader may take the terminal's `SharedWriter` while holding this lock;
/// nothing takes the two in the reverse order.
struct TermIo {
    ring: RingBuf,
    /// Live output channel into the viewport webview, if attached. Nulled on
    /// the first failed send (webview reloaded) — replay restores on re-attach.
    channel: Option<Channel<InvokeResponseBody>>,
    /// Finds cursor-position queries while no channel is attached, so the
    /// reader can answer them itself (see `dsr`). Reset on attach, because
    /// from then on xterm.js answers.
    dsr: DsrScanner,
}

/// The PTY's single input handle (`take_writer` is once-only), shared by
/// keystroke writes and the reader thread's cursor-query answers. `close`
/// takes the writer out (`None`) before anything else, so ConPTY can flush and
/// tear down even while the reader still holds a clone of the `Arc`.
type SharedWriter = Arc<Mutex<Option<Box<dyn Write + Send>>>>;

struct Term {
    info: TermInfo,
    master: Box<dyn MasterPty + Send>,
    writer: SharedWriter,
    killer: Box<dyn ChildKiller + Send + Sync>,
    io: Arc<Mutex<TermIo>>,
    /// `None` until the viewport is first shown for this terminal.
    geometry: Option<ViewportMemory>,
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
    selected: Option<String>,
}

pub struct TermManager(Mutex<TermState>);

impl TermManager {
    pub fn new() -> Self {
        TermManager(Mutex::new(TermState {
            terms: HashMap::new(),
            order: Vec::new(),
            selected: None,
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TermState> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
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
        let cwd = normalize_cwd(cwd)?;
        if let Startup::Command(line) = startup {
            check_command_line(line)?;
        }
        let shell = detect_shell();
        // Minted before the spawn so the shell can carry its own id.
        let ts = chrono::Utc::now().timestamp_millis();
        let id = next_id(ts);

        let pair = native_pty_system()
            .openpty(PtySize { rows: 30, cols: 120, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("Couldn't open a pseudo-terminal: {e}"))?;
        let mut cmd = CommandBuilder::new(&shell);
        cmd.cwd(&cwd);
        clear_parent_session_env(&mut cmd);
        // Tell Claude Code (and anything else using the supports-hyperlinks
        // check) that this terminal renders OSC 8 hyperlinks. Without it, a dock
        // launched from Explorer has no TERM_PROGRAM or WT_SESSION, so Claude
        // prints URLs as plain text. Its renderer then breaks a long URL across
        // rows with real line breaks, and only the first row is clickable. An
        // OSC 8 link carries the whole URL however it wraps. XtermPane opens it.
        cmd.env("FORCE_HYPERLINK", "1");
        // The control API's handle for this terminal, so a script or session
        // running inside it can close or report its own terminal. Documented
        // in docs/terminal-api.md.
        cmd.env("CLAUDE_DOCK_TERMINAL_ID", &id);
        // The control CLI's full path, so scripts inside a dock terminal can
        // find it without PATH. Only set when the exe really sits beside ours.
        if let Some(ctl) = ctl_path() {
            cmd.env("CLAUDE_DOCK_CTL", ctl);
        }
        // The pipe this dock serves, so a script that speaks the raw protocol
        // reaches this dock. A debug build serves a different pipe from the
        // release build. Documented in docs/terminal-api.md.
        #[cfg(windows)]
        cmd.env("CLAUDE_DOCK_PIPE", crate::ipc::PIPE_NAME);
        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("Couldn't start {shell}: {e}"))?;
        // Drop the slave NOW: a lingering slave handle keeps the ConPTY pipe
        // writable and the reader would never see EOF after the shell exits.
        drop(pair.slave);

        let shell_pid = child
            .process_id()
            .ok_or_else(|| "Shell started but reported no PID.".to_string())?;
        let killer = child.clone_killer();
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("Couldn't read from the terminal: {e}"))?;
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("Couldn't write to the terminal: {e}"))?;
        let line = startup_line(app, &cwd, &startup);
        if let Some(line) = &line {
            // The console input buffer holds the line until the shell reads it,
            // so writing immediately after spawn is race-free.
            let _ = writer.write_all(format!("{line}\r").as_bytes());
            let _ = writer.flush();
        }
        let writer: SharedWriter = Arc::new(Mutex::new(Some(writer)));

        let mut info = TermInfo {
            id: id.clone(),
            cwd: cwd.clone(),
            title: default_title(&cwd),
            repo_root: crate::repo::root_of_path(&cwd),
            shell_pid,
            created_at: ts,
            alive: true,
            exit_code: None,
            linked: true,
        };
        let io = Arc::new(Mutex::new(TermIo {
            ring: RingBuf::new(),
            channel: None,
            dsr: DsrScanner::default(),
        }));

        {
            let io = io.clone();
            let writer = writer.clone();
            let id = id.clone();
            std::thread::spawn(move || reader_loop(reader, io, writer, id));
        }
        {
            // The waiter owns the child and blocks on wait() — instant, poll-free
            // exit detection. Kill requests go through the cloned killer instead.
            let app = app.clone();
            let pids = pids.clone();
            let id = id.clone();
            std::thread::spawn(move || {
                let code = child.wait().map(|s| s.exit_code()).unwrap_or(0);
                on_child_exit(&app, &pids, &id, shell_pid, code);
            });
        }

        {
            let mut st = self.lock();
            // Same-folder terminals (the common quick-session pattern) get a
            // " (2)" suffix so the list stays tellable apart. A caller-chosen
            // title is kept exactly as given.
            match title.map(str::trim).filter(|t| !t.is_empty()) {
                Some(t) => info.title = t.to_string(),
                None => {
                    let existing: Vec<String> =
                        st.terms.values().map(|t| t.info.title.clone()).collect();
                    info.title = dedup_title(&existing, &info.title);
                }
            }
            st.terms.insert(
                id.clone(),
                Term {
                    info: info.clone(),
                    master: pair.master,
                    writer,
                    killer,
                    io,
                    geometry: None,
                },
            );
            st.order.push(id.clone());
        }
        pids.lock().unwrap_or_else(|p| p.into_inner()).insert(shell_pid, id.clone());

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
            let was_selected = st.selected.as_deref() == Some(id);
            if was_selected {
                st.selected = None;
            }
            (term, was_selected)
        };
        pids.lock().unwrap_or_else(|p| p.into_inner()).remove(&term.info.shell_pid);

        // Teardown order matters: writer first (lets ConPTY flush), then the
        // master (closes the pseudoconsole → reader EOFs → console clients are
        // terminated), then a best-effort kill for stragglers. The writer is
        // taken out of its slot rather than dropped with the `Arc`, because the
        // reader thread holds a clone of that `Arc` until EOF.
        let Term { writer, master, mut killer, .. } = term;
        drop(writer.lock().unwrap_or_else(|p| p.into_inner()).take());
        drop(master);
        let _ = killer.kill();

        if was_selected {
            if let Some(vp) = app.get_webview_window("terminal") {
                let _ = vp.hide();
            }
            set_link_enabled(false);
        }
        logging::log(&format!("TERM close id={id}"));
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
        let st = self.lock();
        let t = st
            .terms
            .get(id)
            .ok_or_else(|| "That terminal is no longer open.".to_string())?;
        let mut slot = t.writer.lock().unwrap_or_else(|p| p.into_inner());
        let w = slot
            .as_mut()
            .ok_or_else(|| "That terminal is no longer open.".to_string())?;
        w.write_all(data.as_bytes())
            .and_then(|()| w.flush())
            .map_err(|e| format!("Terminal write failed: {e}"))
    }

    pub fn resize(&self, id: &str, rows: u16, cols: u16) -> Result<(), String> {
        let st = self.lock();
        let t = st
            .terms
            .get(id)
            .ok_or_else(|| "That terminal is no longer open.".to_string())?;
        t.master
            .resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("Terminal resize failed: {e}"))
    }

    /// Bind the viewport's output channel. Replay-then-live with no gap or
    /// duplication: both happen under the `TermIo` lock the reader also takes.
    pub fn attach(&self, id: &str, channel: Channel<InvokeResponseBody>) -> Result<(), String> {
        let io = {
            let st = self.lock();
            st.terms
                .get(id)
                .ok_or_else(|| "That terminal is no longer open.".to_string())?
                .io
                .clone()
        };
        let mut g = io.lock().unwrap_or_else(|p| p.into_inner());
        let snap = g.ring.snapshot();
        if !snap.is_empty() {
            let _ = channel.send(InvokeResponseBody::Raw(snap));
        }
        g.channel = Some(channel);
        // xterm.js answers cursor queries from here on. A partial query carried
        // from before the attach must not be completed and answered again.
        g.dsr.reset();
        Ok(())
    }

    /// Select a terminal (show + position the viewport) or deselect (hide it).
    pub fn select<R: Runtime>(&self, app: &AppHandle<R>, id: Option<String>) -> Result<(), String> {
        match id {
            Some(id) => {
                // The outgoing terminal keeps where its viewport ended up,
                // including moves that skip the drag loop, such as Aero Snap.
                self.remember_geometry(app);
                {
                    let mut st = self.lock();
                    if !st.terms.contains_key(&id) {
                        return Err("That terminal is no longer open.".to_string());
                    }
                    st.selected = Some(id);
                }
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
        TerminalsPayload { terminals, selected: st.selected.clone() }
    }

    /// Shells still running — the quit guard's "you'd kill N terminals" count.
    pub fn live_count(&self) -> usize {
        self.lock().terms.values().filter(|t| t.info.alive).count()
    }

    /// True when the user is looking at `terminal_id` right now — it's the
    /// selection AND the viewport is visible AND foreground. Toast suppression
    /// for dock-hosted sessions hangs off this.
    pub fn is_attended<R: Runtime>(&self, app: &AppHandle<R>, terminal_id: &str) -> bool {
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

    /// Link or unlink the viewport and the panel for terminal `id`. Neither
    /// window moves: turning the link on adopts the offset they have now.
    pub fn set_linked<R: Runtime>(&self, app: &AppHandle<R>, id: &str, linked: bool) -> Result<(), String> {
        let is_selected = {
            let mut st = self.lock();
            let t = st
                .terms
                .get_mut(id)
                .ok_or_else(|| "That terminal is no longer open.".to_string())?;
            t.info.linked = linked;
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
        let mut st = self.lock();
        if let Some(id) = st.selected.clone() {
            if let Some(t) = st.terms.get_mut(&id) {
                t.geometry = Some(mem);
            }
        }
    }

    /// Shows the viewport for the selected terminal, placed from that
    /// terminal's link flag and remembered geometry, and records where it went.
    fn show_selected<R: Runtime>(&self, app: &AppHandle<R>, focus: bool) {
        let (id, linked, memory) = {
            let st = self.lock();
            let Some(id) = st.selected.clone() else {
                return;
            };
            let Some(t) = st.terms.get(&id) else {
                return;
            };
            (id, t.info.linked, t.geometry)
        };
        let placed = show_viewport(app, focus, linked, memory);
        set_link_enabled(linked);
        if let Some(mem) = placed {
            if let Some(t) = self.lock().terms.get_mut(&id) {
                t.geometry = Some(mem);
            }
        }
    }

    fn emit<R: Runtime>(&self, app: &AppHandle<R>) {
        let _ = app.emit("terminals-update", self.payload());
    }
}

impl Default for TermManager {
    fn default() -> Self {
        Self::new()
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
/// unlinked terminal goes back to its remembered rect, pulled onto the nearest
/// monitor's work area if that rect is now off-screen.
fn show_viewport<R: Runtime>(
    app: &AppHandle<R>,
    focus: bool,
    linked: bool,
    memory: Option<ViewportMemory>,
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
        let (_, panel_vis) = window_rects(&panel)?;
        let (vp_outer, vp_vis) = window_rects(&vp)?;
        let inner = vp.inner_size().ok()?;
        let inner = (inner.width as i32, inner.height as i32);
        let hwnd = panel.hwnd().ok()?.0 as isize;
        let (wx, wy, ww, wh) = crate::win::monitor::work_area_of(hwnd)?;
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
                let (x, y, w, h) = crate::win::monitor::work_area_of_rect(m.vp.x, m.vp.y, m.vp.w, m.vp.h)?;
                placement::clamp_into(m.vp, Rect { x, y, w, h })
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
        let _ = (&panel, linked, memory);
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
fn window_rects<R: Runtime>(w: &tauri::WebviewWindow<R>) -> Option<(placement::Rect, placement::Rect)> {
    let pos = w.outer_position().ok()?;
    let size = w.outer_size().ok()?;
    let outer = placement::Rect { x: pos.x, y: pos.y, w: size.width as i32, h: size.height as i32 };
    let hwnd = w.hwnd().ok()?.0 as isize;
    let visible = crate::win::monitor::visible_bounds_of(hwnd)
        .map(|(x, y, w, h)| placement::Rect { x, y, w, h })
        .unwrap_or(outer);
    Some((outer, visible))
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

/// Pump PTY output into the ring + the attached channel until EOF. A failed
/// channel send means the viewport webview went away (reload) — null it and
/// let the next attach replay from the ring.
///
/// While no channel is attached, the reader stands in for xterm.js and answers
/// cursor-position queries itself (see `dsr`). The viewport builds a pane's
/// xterm only when that terminal is first selected, so a terminal created
/// without selection, or selected and then replaced before the viewport
/// rendered it, would otherwise never boot its shell.
fn reader_loop(
    mut reader: Box<dyn Read + Send>,
    io: Arc<Mutex<TermIo>>,
    writer: SharedWriter,
    id: String,
) {
    let mut buf = vec![0u8; 64 * 1024];
    let mut answered_once = false;
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let chunk = &buf[..n];
                let mut g = io.lock().unwrap_or_else(|p| p.into_inner());
                if g.channel.is_none() {
                    let answered = answer_queries(&mut g.dsr, chunk, &writer);
                    if answered > 0 && !answered_once {
                        // First one only — a TUI that re-queries would flood the log.
                        logging::log(&format!("TERM dsr-answer id={id}"));
                        answered_once = true;
                    }
                    let stored = if answered > 0 { dsr::strip_queries(chunk) } else { chunk.to_vec() };
                    g.ring.append(&stored);
                    continue;
                }
                g.ring.append(chunk);
                if let Some(ch) = &g.channel {
                    if ch.send(InvokeResponseBody::Raw(chunk.to_vec())).is_err() {
                        g.channel = None;
                    }
                }
            }
        }
    }
    logging::log(&format!("TERM reader-eof id={id}"));
}

/// Answer every cursor-position query in `chunk` with `dsr::DSR_ANSWER`, and
/// return how many were answered. A closed terminal (writer already taken)
/// answers nothing.
fn answer_queries(scanner: &mut DsrScanner, chunk: &[u8], writer: &SharedWriter) -> usize {
    let queries = scanner.scan(chunk);
    if queries == 0 {
        return 0;
    }
    let mut slot = writer.lock().unwrap_or_else(|p| p.into_inner());
    let Some(w) = slot.as_mut() else {
        return 0;
    };
    for _ in 0..queries {
        let _ = w.write_all(dsr::DSR_ANSWER).and_then(|()| w.flush());
    }
    queries
}

/// Waiter-thread callback: mark the terminal dead (keeping its scrollback) and
/// release its PID so the watcher can never mis-associate a recycled one.
fn on_child_exit<R: Runtime>(
    app: &AppHandle<R>,
    pids: &ShellPids,
    id: &str,
    shell_pid: u32,
    exit_code: u32,
) {
    pids.lock().unwrap_or_else(|p| p.into_inner()).remove(&shell_pid);
    // The manager may already have dropped the entry (explicit close) — then
    // there's nothing to mark and nothing to emit.
    let Some(mgr) = app.try_state::<TermManager>() else {
        return;
    };
    let marked = {
        let mut st = mgr.lock();
        match st.terms.get_mut(id) {
            Some(t) => {
                t.info.alive = false;
                t.info.exit_code = Some(exit_code);
                true
            }
            None => false,
        }
    };
    if marked {
        logging::log(&format!("TERM exit id={id} code={exit_code}"));
        mgr.emit(app);
    }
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

/// Filename of the control-API command-line client, built beside the app exe.
pub(crate) const CTL_EXE: &str = "claude-dock-ctl.exe";

/// Full path of `claude-dock-ctl.exe` if it sits beside the running app exe —
/// `target/debug/` in dev, the install directory once bundled.
fn ctl_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let ctl = exe.parent()?.join(CTL_EXE);
    ctl.is_file().then_some(ctl)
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
const PARENT_SESSION_VARS: &[&str] = &[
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
/// so a `claude` started in it is an independent session. Shared with the
/// hidden usage-refresh session (`crate::refresh`), which starts `claude` too.
pub(crate) fn clear_parent_session_env(cmd: &mut CommandBuilder) {
    for var in PARENT_SESSION_VARS {
        cmd.env_remove(var);
    }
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

    // -- RingBuf ------------------------------------------------------------

    #[test]
    fn ring_keeps_everything_under_cap() {
        let mut r = RingBuf::new();
        r.append(b"hello\nworld\n");
        assert_eq!(r.snapshot(), b"hello\nworld\n");
    }

    #[test]
    fn ring_overflow_trims_the_front_to_a_line_boundary() {
        let mut r = RingBuf::new();
        // After the overflow drain, line1's newline sits within TRIM_SCAN of
        // the new front, so the rest of line1 is dropped too and the replay
        // starts cleanly at line2.
        let line1 = [b"a".repeat(2000), b"\n".to_vec()].concat();
        let line2 = [b"b".repeat(RING_CAP - 1000), b"\n".to_vec()].concat();
        r.append(&line1);
        r.append(&line2);
        let snap = r.snapshot();
        assert!(snap.len() <= RING_CAP);
        assert_eq!(snap.first(), Some(&b'b'), "must start at the line2 boundary");
        assert!(snap.ends_with(b"\n"));
    }

    #[test]
    fn ring_giant_single_chunk_keeps_only_the_tail() {
        let mut r = RingBuf::new();
        let mut giant = b"x".repeat(RING_CAP * 2);
        giant.extend_from_slice(b"\nfinal\n");
        r.append(&giant);
        let snap = r.snapshot();
        assert!(snap.len() <= RING_CAP);
        assert!(snap.ends_with(b"final\n"));
    }

    #[test]
    fn ring_without_a_nearby_newline_keeps_the_mid_line_cut() {
        // No newline within TRIM_SCAN: the trim gives up rather than scanning
        // the whole ring (a mid-sequence start is self-correcting on redraw).
        let mut r = RingBuf::new();
        r.append(&b"y".repeat(RING_CAP + 100));
        assert_eq!(r.snapshot().len(), RING_CAP);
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
        cmd.env("CLAUDE_CONFIG_DIR", r"D:\ClaudeHome");
        cmd.env("CLAUDE_CODE_USE_BEDROCK", "1");
        clear_parent_session_env(&mut cmd);
        assert!(cmd.get_env("CLAUDE_CODE_CHILD_SESSION").is_none());
        assert!(cmd.get_env("CLAUDE_CODE_MESSAGING_TOKEN").is_none());
        assert!(cmd.get_env("CLAUDECODE").is_none());
        assert!(cmd.get_env("CLAUDE_CONFIG_DIR").is_some());
        assert!(cmd.get_env("CLAUDE_CODE_USE_BEDROCK").is_some());
    }

    // -- headless cursor-query answers ------------------------------------------

    /// A `Write` that records everything written, readable after the writer
    /// has been moved into a `SharedWriter`.
    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<u8>>>);

    impl Write for Recorder {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn answer_queries_replies_once_per_query_even_when_split() {
        let rec = Recorder::default();
        let writer: SharedWriter = Arc::new(Mutex::new(Some(Box::new(rec.clone()))));
        let mut scanner = DsrScanner::default();
        assert_eq!(answer_queries(&mut scanner, b"PowerShell \x1b[6n", &writer), 1);
        assert_eq!(answer_queries(&mut scanner, b"\x1b[", &writer), 0);
        assert_eq!(answer_queries(&mut scanner, b"6n", &writer), 1);
        assert_eq!(answer_queries(&mut scanner, b"prompt> ", &writer), 0);
        assert_eq!(*rec.0.lock().unwrap(), [dsr::DSR_ANSWER, dsr::DSR_ANSWER].concat());
    }

    #[test]
    fn answer_queries_writes_nothing_after_close_took_the_writer() {
        let rec = Recorder::default();
        let writer: SharedWriter = Arc::new(Mutex::new(Some(Box::new(rec.clone()))));
        drop(writer.lock().unwrap().take());
        let mut scanner = DsrScanner::default();
        assert_eq!(answer_queries(&mut scanner, b"\x1b[6n", &writer), 0);
        assert!(rec.0.lock().unwrap().is_empty());
    }

    #[test]
    fn default_title_is_the_leaf_folder() {
        assert_eq!(default_title("D:\\Dev\\ClaudeDock"), "ClaudeDock");
        assert_eq!(default_title("C:\\"), "C:");
    }
}
