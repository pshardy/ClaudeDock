// Hidden usage-refresh session: a singleton, invisible Claude Code TUI that
// exists solely to force a fresh account-usage (5h / weekly) reading on demand.
//
// Why this exists: those numbers reach ClaudeDock ONLY through the status-line
// command, which needs an interactive TUI session — and the VS Code extension
// never invokes it. So when your active work is in the extension, the strip goes
// stale. This module lets a "refresh" button force an update. It drives the
// *official* `claude` binary (no OAuth-token reuse — the token never leaves
// Claude Code, exactly like typing `claude` in a terminal).
//
// **It spends no quota.** The refresh does not ask the model anything. It types
// the `/usage` slash command, which fetches the account's plan usage from the
// server and renders it in a dialog; closing that dialog makes the status line
// redraw, now carrying `rate_limits`. No assistant turn runs, so no tokens are
// billed and the session's conversation stays empty however many times you press
// the button. (Verified on claude 2.1.246; an earlier design spent one tiny
// haiku turn per press, which cost quota AND grew the transcript every time.)
//
// Three details the `/usage` cycle depends on, each verified against a real
// ConPTY — see `run_usage_cycle`:
//   - a fresh boot alone does NOT carry `rate_limits`, so a session is still
//     needed; only `/usage` populates the reading,
//   - the slash-command menu takes the first Enter (it completes the entry), so
//     TWO Enters are needed to submit,
//   - the status line does not redraw while the dialog is open, so the dialog
//     must be closed with Esc before the reading can reach us.
//
// It is deliberately invisible. It runs under a `--session-id` we generate, so:
//   - it never appears in the Terminals list (it's never registered with
//     `TermManager` — this is its own minimal PTY), and
//   - it never appears in the active-sessions list (the watcher actor drops its
//     poll / hook / status by that id — see `actor::run`), and
//   - it never appears among your Remote Control sessions: `--settings` points at
//     our own file, which sets `disableRemoteControl` for THIS session only (see
//     `REFRESH_SETTINGS_JSON`). Every other session keeps Remote Control exactly
//     as the user configured it.
// The one thing NOT filtered is its account usage — that's the whole point, and
// usage is account-global regardless of which session reported it.
//
// Lifecycle: nothing runs until the first refresh. The first press cold-starts
// the session and then runs one `/usage` cycle on a worker thread; the refresh
// dir is a fresh, untrusted folder, so claude shows its one-time "trust this
// folder?" prompt first — the drain thread accepts it automatically (see
// `drain`). Later presses reuse the session and run another cycle. It stays
// alive until the app exits (dropping the managed state kills the shell). A
// press while a cycle is still running is ignored; the cycle retries on its own.
// The singleton is enforced by the state lock: a second refresh can't spawn
// while one is live.
//
// The drain thread is also the session's stand-in terminal emulator. There is no
// xterm.js behind this PTY, and portable-pty 0.9 creates every ConPTY with
// PSEUDOCONSOLE_INHERIT_CURSOR — conhost opens by asking the "terminal" where the
// cursor is (`ESC[6n`) and blocks ALL console clients until something answers.
// Unanswered, the shell never boots, the typed launch line is never read, and the
// session wedges forever with no error anywhere (this shipped: every spawn before
// 2026-07 wedged this way). So `drain` answers every cursor-position query for
// the session's life. Drain also feeds the cycle worker two signals it can't get
// any other way: when output last arrived (so a cold start is typed into only
// once the TUI has settled) and whether the `/usage` dialog has rendered.
//
// And because a wedged-or-dead claude leaves the shell alive (`alive` tracks the
// shell), liveness alone can't be trusted: the watcher marks sessions that
// actually produce a usage report (`confirm_usage`), and a live session whose
// last cycle was never answered is killed and respawned instead of reused (see
// `plan`).

pub(crate) mod fable;

use crate::logging;
use crate::ptyhost::dsr::{DsrScanner, DSR_ANSWER};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Runtime};

/// Every refresh session we've spawned this run, mapped to the epoch ms of its
/// last usage report (0 = none yet). The watcher actor reads the keys to drop
/// these sessions from the poll / hook / status streams (but NOT from `Usage`),
/// and writes the timestamps via `confirm_usage` when a usage report arrives
/// bearing one of these ids — that's how the cycle worker knows its `/usage` was
/// actually delivered, and how `refresh` distinguishes a working session from a
/// wedged one. Entries are inserted the instant *before* spawn, so an event can
/// never beat the filter; dead sessions' entries are kept (a respawn's brief
/// overlap with a dead session's last poll record is still filtered).
pub type RefreshRegistry = Arc<Mutex<HashMap<String, i64>>>;

pub fn new_refresh_registry() -> RefreshRegistry {
    Arc::new(Mutex::new(HashMap::new()))
}

/// Record that `session_id` — if it is one of ours — just produced a usage
/// report. Called by the watcher actor on every `Usage` event. `Usage` is only
/// built when the status-line payload actually carried `rate_limits` (see
/// `ipc::parse_usage`), so this is an exact "a real reading arrived" signal, not
/// merely "the status line ran".
pub fn confirm_usage(reg: &RefreshRegistry, session_id: Option<&str>) {
    let Some(id) = session_id else { return };
    let mut map = reg.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(ts) = map.get_mut(id) {
        if *ts == 0 {
            logging::log(&format!("REFRESH confirmed session={id}"));
        }
        *ts = now_ms();
    }
}

/// Ignore repeat presses within this window. Nothing here costs quota any more,
/// but a second cycle would just fight the first one for the input box.
const DEBOUNCE_MS: i64 = 2_000;

/// How long a spawn/cycle gets to produce a usage report before the session is
/// judged a dud and replaced on the next press. Only reached once the cycle
/// worker has finished and given up (a running cycle blocks presses on its own),
/// so this is a backstop rather than the normal timing path.
const CONFIRM_GRACE_MS: i64 = 30_000;

/// How many times one press retries the `/usage` cycle before giving up. Retries
/// are free — no model runs — so the loop errs toward trying again rather than
/// leaving the strip stale.
const CYCLE_ATTEMPTS: usize = 3;

/// A cold start must not be typed into before the TUI is up: keystrokes sent to
/// a still-booting claude are simply lost. The worker waits for the PTY to go
/// quiet for `SETTLE_QUIET_MS`, but never types before `SETTLE_MIN_MS` and never
/// waits longer than `SETTLE_CAP_MS`.
const SETTLE_MIN_MS: u64 = 4_000;
const SETTLE_QUIET_MS: i64 = 1_500;
const SETTLE_CAP_MS: u64 = 60_000;

/// Pause between typing `/usage` and each Enter, so the slash-command menu has
/// rendered before the first Enter completes the entry.
const SLASH_MENU_MS: u64 = 900;

/// How long to wait for the `/usage` dialog to render before calling the attempt
/// a miss.
const DIALOG_WAIT_MS: u64 = 20_000;

/// Pause after the dialog appears, before Esc closes it. The plan numbers are
/// already in the first render; this is slack, not a fetch wait.
const DIALOG_SETTLE_MS: u64 = 800;

/// How long to wait, after closing the dialog, for the status line's reading to
/// travel status-line -> hook -> watcher and stamp `confirm_usage`.
const CONFIRM_WAIT_MS: i64 = 15_000;

/// Backspaces typed before `/usage`, to clear anything a previous attempt left
/// half-typed in the input box. An unsubmitted `/usage` plus a fresh one would
/// otherwise submit `/usage/usage` as a real prompt — the one way this design
/// could still spend quota. Backspace is used rather than Esc because two Escs
/// in quick succession open Claude Code's rewind picker.
const CLEAR_INPUT_BACKSPACES: usize = 64;

const ESC: &[u8] = b"\x1b";
const ENTER: &[u8] = b"\r";
const BACKSPACE: u8 = 0x7f;

/// The PTY input handle, shared between the cycle worker, the drain thread
/// (which presses Enter to accept the one-time folder-trust prompt) and the
/// cursor-query responder. A mutex so no two writers interleave a partial line.
type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// What the drain thread tells the cycle worker about the session's screen.
/// Drain is the only reader of the PTY, so these two facts have no other source.
#[derive(Default)]
struct Signals {
    /// Epoch ms of the last PTY output. The worker waits for this to stop moving
    /// before it types into a cold-starting TUI.
    last_output_ms: AtomicI64,
    /// Raised when the `/usage` dialog's text has appeared. The worker clears it
    /// before each attempt, so a raised flag always means "this attempt's dialog".
    dialog: AtomicBool,
    /// Rolling tail of recent output, so `is_usage_dialog` still matches when the
    /// dialog's words land split across reads. Cleared with `dialog`.
    window: Mutex<String>,
}

/// The dialog's text is a few KB; a window this size holds a whole render with
/// room to spare, and is small enough that unrelated output can't accumulate the
/// marker words by coincidence.
const WINDOW_BYTES: usize = 32 * 1024;

impl Signals {
    /// Start a fresh observation: forget the previous attempt's dialog.
    fn clear(&self) {
        self.dialog.store(false, Ordering::Relaxed);
        self.window
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    fn dialog_seen(&self) -> bool {
        self.dialog.load(Ordering::Relaxed)
    }

    /// Called by drain for every chunk read.
    fn note_output(&self, chunk: &str) {
        self.last_output_ms.store(now_ms(), Ordering::Relaxed);
        if self.dialog.load(Ordering::Relaxed) {
            return; // already seen; nothing to scan for
        }
        let mut w = self.window.lock().unwrap_or_else(|p| p.into_inner());
        w.push_str(chunk);
        if w.len() > WINDOW_BYTES {
            let cut = w.len() - WINDOW_BYTES;
            // Trim on a char boundary; the window is a rolling tail, so losing a
            // few extra bytes is fine.
            let cut = (cut..w.len())
                .find(|i| w.is_char_boundary(*i))
                .unwrap_or(w.len());
            w.drain(..cut);
        }
        if is_usage_dialog(&w) {
            self.dialog.store(true, Ordering::Relaxed);
            w.clear();
        }
    }

    /// Milliseconds since the last PTY output, or `i64::MAX` if none has arrived.
    fn quiet_for_ms(&self) -> i64 {
        match self.last_output_ms.load(Ordering::Relaxed) {
            0 => i64::MAX,
            ts => now_ms().saturating_sub(ts),
        }
    }
}

/// A live refresh session. Dropping it tears down the shell (and the `claude`
/// inside), so replacing this on respawn — or clearing it at app exit — is the
/// shutdown.
struct Live {
    /// The PTY input handle — where the cycle worker types. Shared with the drain
    /// thread so it can answer cursor queries and accept the folder-trust prompt.
    writer: SharedWriter,
    /// Kept so the pseudo-console stays open for the session's life.
    _master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    session_id: String,
    /// Flipped false by the waiter thread when the shell exits, so the next
    /// refresh cold-starts a replacement instead of typing into a dead pipe.
    alive: Arc<AtomicBool>,
    /// What drain sees on screen. Read by the cycle worker.
    signals: Arc<Signals>,
    /// True while a `/usage` cycle worker is running on this session. A press
    /// during that window is ignored — the worker retries by itself, and a second
    /// worker would type into the same input box.
    cycling: Arc<AtomicBool>,
}

impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.killer.kill();
        logging::log(&format!("REFRESH drop session={}", self.session_id));
    }
}

struct RefreshState {
    live: Option<Live>,
    /// Epoch ms of the last spawn / cycle start — the debounce anchor.
    last_action_ms: i64,
}

/// The managed singleton the `refresh_usage` command drives.
pub struct RefreshManager {
    state: Mutex<RefreshState>,
    registry: RefreshRegistry,
}

/// What a `refresh()` call should do, given the current session + timing. Pure
/// so the singleton guarantee ("never spawn a second live session") and the
/// dud-replacement rule are unit-tested without touching a real PTY.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    /// No live session (first press, or the previous one died) — cold-start one.
    Spawn,
    /// A live session exists but its last cycle was never answered by a usage
    /// report — kill it and cold-start a replacement. A dead-inside session
    /// (claude gone, shell alive) accepts keystrokes forever without ever
    /// producing anything; without this, one bad spawn bricks the button until
    /// app restart.
    Respawn,
    /// A live, confirmed-working session exists — run another `/usage` cycle.
    Cycle,
    /// A cycle is already running, the press is too soon after the last one, or
    /// the last cycle is still within its grace window — do nothing.
    Debounced,
}

fn plan(
    has_live: bool,
    cycling: bool,
    now_ms: i64,
    last_action_ms: i64,
    last_confirm_ms: i64,
    debounce_ms: i64,
    grace_ms: i64,
) -> Action {
    if !has_live {
        // Nothing live to drive — always (re)spawn, debounce notwithstanding.
        return Action::Spawn;
    }
    if cycling {
        // A worker owns the input box; it retries on its own.
        return Action::Debounced;
    }
    if now_ms.saturating_sub(last_action_ms) < debounce_ms {
        return Action::Debounced;
    }
    // Was the last spawn/cycle answered by a usage report from this session?
    if last_confirm_ms >= last_action_ms {
        return Action::Cycle;
    }
    if now_ms.saturating_sub(last_action_ms) < grace_ms {
        // Unanswered but the report may still be in flight — don't tear down a
        // session that is about to succeed.
        return Action::Debounced;
    }
    Action::Respawn
}

impl RefreshManager {
    pub fn new(registry: RefreshRegistry) -> Self {
        RefreshManager {
            state: Mutex::new(RefreshState { live: None, last_action_ms: 0 }),
            registry,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RefreshState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Force a fresh account-usage reading. Cold-starts the hidden session on the
    /// first call, reuses it after. Returns as soon as the cycle worker is
    /// started; the reading itself arrives asynchronously via the usual
    /// status-line -> `usage-update` path.
    pub fn refresh<R: Runtime>(&self, app: &AppHandle<R>) -> Result<(), String> {
        self.refresh_at(&refresh_dir(app)?)
    }

    /// Tear down the live session now (dropping it kills the shell and the
    /// `claude` inside). Idempotent. The app relies on drop-at-exit instead, but
    /// the end-to-end probe needs an explicit, immediate teardown.
    pub fn shutdown(&self) {
        self.lock().live = None;
    }

    /// The live session's `--session-id`, or `None` when nothing is running. The
    /// app has no use for this; the end-to-end probe reads it to prove a second
    /// press REUSED the session rather than spawning another one.
    pub fn live_session_id(&self) -> Option<String> {
        self.lock().live.as_ref().map(|l| l.session_id.clone())
    }

    /// `refresh` with the session folder injected — the whole logic, kept free of
    /// `AppHandle` so the end-to-end probe (`examples/usage_probe.rs`) can drive
    /// the production path verbatim. The state lock is held across the (fast)
    /// spawn so two near-simultaneous presses can't create two sessions.
    pub fn refresh_at(&self, cwd: &Path) -> Result<(), String> {
        let mut st = self.lock();
        let now = now_ms();
        let has_live = st
            .live
            .as_ref()
            .is_some_and(|l| l.alive.load(Ordering::Relaxed));
        let cycling = st
            .live
            .as_ref()
            .is_some_and(|l| l.cycling.load(Ordering::Relaxed));
        let last_confirm = st.live.as_ref().map_or(0, |l| {
            self.registry
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&l.session_id)
                .copied()
                .unwrap_or(0)
        });
        match plan(
            has_live,
            cycling,
            now,
            st.last_action_ms,
            last_confirm,
            DEBOUNCE_MS,
            CONFIRM_GRACE_MS,
        ) {
            Action::Debounced => Ok(()),
            Action::Cycle => {
                let live = st.live.as_ref().expect("has_live implies Some");
                start_cycle(live, self.registry.clone(), false);
                st.last_action_ms = now;
                logging::log("REFRESH cycle (warm)");
                Ok(())
            }
            act @ (Action::Spawn | Action::Respawn) => {
                if act == Action::Respawn {
                    let stale = st.live.as_ref().expect("Respawn implies live").session_id.clone();
                    logging::log(&format!(
                        "REFRESH respawn — session={stale} never answered its last cycle"
                    ));
                    // Dropped below when replaced; being explicit about the intent.
                }
                let live = self.spawn(cwd)?;
                start_cycle(&live, self.registry.clone(), true);
                st.live = Some(live); // replaces (and thereby kills) any dud
                st.last_action_ms = now;
                Ok(())
            }
        }
    }

    /// Cold-start the hidden session: a shell in a dedicated, config-free folder
    /// that launches `claude` with no prompt at all. Nothing is asked of the
    /// model — the caller's cycle worker drives `/usage` once the TUI is up.
    fn spawn(&self, cwd: &Path) -> Result<Live, String> {
        let uuid = gen_refresh_uuid();
        // Register the id BEFORE the process can emit anything, so the watcher
        // filters its very first poll / hook / status tick. 0 = no usage report
        // from this session yet (see `confirm_usage`).
        self.registry
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(uuid.clone(), 0);

        std::fs::create_dir_all(cwd)
            .map_err(|e| format!("Couldn't create {}: {e}", cwd.display()))?;
        // Rewritten on every spawn, so an edited or deleted file heals itself.
        let settings = settings_path(cwd);
        std::fs::write(&settings, REFRESH_SETTINGS_JSON)
            .map_err(|e| format!("Couldn't write {}: {e}", settings.display()))?;
        let shell = crate::term::detect_shell();
        let pair = native_pty_system()
            .openpty(PtySize { rows: 40, cols: 120, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("Couldn't open a pseudo-terminal: {e}"))?;
        let mut cmd = CommandBuilder::new(&shell);
        cmd.cwd(cwd);
        // Inherited child-session markers would make the hidden claude take
        // itself for the parent session's child (see the helper's comment).
        crate::term::clear_parent_session_env(&mut cmd);
        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("Couldn't start {shell}: {e}"))?;
        // Drop the slave now so the reader sees EOF once the shell exits.
        drop(pair.slave);

        let shell_pid = child.process_id().unwrap_or(0);
        let killer = child.clone_killer();
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("Couldn't read from the refresh terminal: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("Couldn't write to the refresh terminal: {e}"))?;
        // Shared so the drain thread can also write (cursor-query answers and the
        // folder-trust prompt) without racing the cycle worker's keystrokes.
        let writer: SharedWriter = Arc::new(Mutex::new(writer));

        // Launch claude. The console input buffer holds the line until the shell
        // reads it, so writing right after spawn is race-free (same as dock
        // terminals).
        {
            let mut w = writer.lock().unwrap_or_else(|p| p.into_inner());
            w.write_all(launch_line(&uuid, &settings).as_bytes())
                .and_then(|()| w.flush())
                .map_err(|e| format!("Couldn't launch the refresh session: {e}"))?;
        }

        let alive = Arc::new(AtomicBool::new(true));
        let signals = Arc::new(Signals::default());
        // Drain thread: a TUI emits a lot; if we never read, the PTY buffer fills
        // and the child blocks. We discard everything — usage flows out of band
        // via the status-line hook, not this pipe — while answering cursor
        // queries, accepting the folder-trust prompt, and raising the cycle
        // worker's screen signals (see `drain`).
        {
            let uuid = uuid.clone();
            let writer = writer.clone();
            let signals = signals.clone();
            std::thread::spawn(move || drain(reader, uuid, writer, signals));
        }
        // Waiter thread: mark the session dead on exit so the next refresh
        // respawns instead of typing into a closed pipe.
        {
            let alive = alive.clone();
            let uuid = uuid.clone();
            std::thread::spawn(move || {
                let _ = child.wait();
                alive.store(false, Ordering::Relaxed);
                logging::log(&format!("REFRESH exited session={uuid}"));
            });
        }

        logging::log(&format!(
            "REFRESH spawn session={uuid} shell={shell} pid={shell_pid} cwd={}",
            cwd.display()
        ));
        Ok(Live {
            writer,
            _master: pair.master,
            killer,
            session_id: uuid,
            alive,
            signals,
            cycling: Arc::new(AtomicBool::new(false)),
        })
    }
}

/// Start one `/usage` cycle on `live`, on its own thread, unless one is already
/// running. `cold` means the session was just spawned, so the worker must wait
/// for the TUI to come up before typing.
fn start_cycle(live: &Live, registry: RefreshRegistry, cold: bool) {
    if live
        .cycling
        .swap(true, Ordering::SeqCst)
    {
        return; // a worker already owns the input box
    }
    let writer = live.writer.clone();
    let signals = live.signals.clone();
    let alive = live.alive.clone();
    let cycling = live.cycling.clone();
    let session_id = live.session_id.clone();
    std::thread::spawn(move || {
        run_usage_cycle(&writer, &signals, &registry, &session_id, &alive, cold);
        cycling.store(false, Ordering::SeqCst);
    });
}

/// Drive `/usage` until the watcher confirms a reading, or the attempts run out.
///
/// The sequence, and why each step is there (all verified against a real ConPTY
/// on claude 2.1.246):
///   1. Wait for the TUI to settle. Keystrokes sent to a still-booting claude are
///      swallowed with no error — the single most likely way this silently does
///      nothing.
///   2. Close a dialog a previous attempt left open, then backspace the input box
///      clear. Without the backspaces, an unsubmitted `/usage` from a missed
///      attempt would combine with this one into `/usage/usage` — a real prompt,
///      which would spend quota and get a model reply.
///   3. Type `/usage`, then Enter TWICE. The slash-command menu takes the first
///      Enter to complete the entry; the second submits. When no menu is showing
///      the first Enter submits and the second is a no-op on an empty box, so the
///      pair is correct either way.
///   4. Wait for the dialog to render — that is the proof the fetch happened.
///   5. Esc to close it. The status line does not redraw while the dialog is up,
///      so without this the reading never leaves the session.
///   6. Wait for `confirm_usage` to stamp the registry. That only happens when a
///      status-line payload carrying `rate_limits` reached the watcher, so it is
///      an exact success signal — not merely "the status line ran".
///
/// No step asks the model to do anything, so a failed attempt costs nothing and
/// the loop simply tries again.
fn run_usage_cycle(
    writer: &SharedWriter,
    signals: &Arc<Signals>,
    registry: &RefreshRegistry,
    session_id: &str,
    alive: &Arc<AtomicBool>,
    cold: bool,
) {
    let min_settle = if cold { SETTLE_MIN_MS } else { 0 };
    for attempt in 1..=CYCLE_ATTEMPTS {
        if !alive.load(Ordering::Relaxed) {
            logging::log(&format!("REFRESH cycle abandoned — session={session_id} is gone"));
            return;
        }
        wait_until_settled(signals, min_settle, SETTLE_CAP_MS);

        // A dialog left open by an earlier attempt would swallow what we type.
        if signals.dialog_seen() {
            signals.clear();
            send(writer, ESC);
            std::thread::sleep(Duration::from_millis(DIALOG_SETTLE_MS));
        }
        send(writer, &[BACKSPACE; CLEAR_INPUT_BACKSPACES]);
        std::thread::sleep(Duration::from_millis(200));

        let started = now_ms();
        signals.clear();
        send(writer, b"/usage");
        std::thread::sleep(Duration::from_millis(SLASH_MENU_MS));
        send(writer, ENTER);
        std::thread::sleep(Duration::from_millis(SLASH_MENU_MS));
        send(writer, ENTER);

        if !wait_for(DIALOG_WAIT_MS, || signals.dialog_seen()) {
            logging::log(&format!(
                "REFRESH cycle attempt {attempt}/{CYCLE_ATTEMPTS} — no /usage dialog, retrying"
            ));
            continue;
        }
        std::thread::sleep(Duration::from_millis(DIALOG_SETTLE_MS));
        signals.clear();
        send(writer, ESC);

        if wait_for(CONFIRM_WAIT_MS as u64, || {
            confirmed_after(registry, session_id, started)
        }) {
            logging::log(&format!("REFRESH cycle ok session={session_id} attempt={attempt}"));
            return;
        }
        logging::log(&format!(
            "REFRESH cycle attempt {attempt}/{CYCLE_ATTEMPTS} — dialog closed but no usage report"
        ));
    }
    logging::log(&format!(
        "REFRESH cycle gave up session={session_id} after {CYCLE_ATTEMPTS} attempts"
    ));
}

/// Wait for the PTY to stop producing output, so we never type into a TUI that
/// is still drawing itself. Returns once output has been quiet for
/// `SETTLE_QUIET_MS` and at least `min_ms` has passed, or at `cap_ms` regardless.
fn wait_until_settled(signals: &Arc<Signals>, min_ms: u64, cap_ms: u64) {
    let start = std::time::Instant::now();
    loop {
        let elapsed = start.elapsed();
        if elapsed >= Duration::from_millis(cap_ms) {
            return;
        }
        if elapsed >= Duration::from_millis(min_ms) && signals.quiet_for_ms() >= SETTLE_QUIET_MS {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Poll `cond` until it holds or `limit_ms` elapses.
fn wait_for(limit_ms: u64, cond: impl Fn() -> bool) -> bool {
    let start = std::time::Instant::now();
    loop {
        if cond() {
            return true;
        }
        if start.elapsed() >= Duration::from_millis(limit_ms) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Whether the watcher has stamped a usage report for `session_id` later than
/// `after_ms` — see `confirm_usage`.
fn confirmed_after(registry: &RefreshRegistry, session_id: &str, after_ms: i64) -> bool {
    registry
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(session_id)
        .copied()
        .unwrap_or(0)
        > after_ms
}

fn send(writer: &SharedWriter, bytes: &[u8]) {
    let mut w = writer.lock().unwrap_or_else(|p| p.into_inner());
    let _ = w.write_all(bytes).and_then(|()| w.flush());
}

/// The dedicated, project-config-free folder the hidden session runs in — no
/// project CLAUDE.md / settings to load, which keeps the session light. Created
/// (if absent) by `spawn`, under the release build's app data dir. A debug build
/// uses a sibling folder there, so the release build's recent-folders menu,
/// which excludes its whole app data dir, never offers the debug folder.
fn refresh_dir<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    Ok(crate::devbuild::release_data_dir(app)
        .ok_or("No app data dir")?
        .join(crate::devbuild::REFRESH_DIR))
}

/// The refresh folders of both builds, lowercased with backslash separators.
/// A session whose cwd is one of these is hidden, even when this build's
/// `RefreshRegistry` does not know its id. That is the case for the other build's
/// refresh session and for the short sessions that `fable` starts.
pub fn hidden_roots<R: Runtime>(app: &AppHandle<R>) -> Vec<String> {
    let Some(base) = crate::devbuild::release_data_dir(app) else {
        return Vec::new();
    };
    crate::devbuild::REFRESH_DIRS
        .iter()
        .map(|name| normalize_dir(&base.join(name).to_string_lossy()))
        .collect()
}

/// Whether `cwd` is one of `roots` (from `hidden_roots`) or inside one.
/// Compares whole path segments, ignoring case and the separator style.
pub fn is_hidden_cwd(cwd: &str, roots: &[String]) -> bool {
    let cwd = normalize_dir(cwd);
    roots.iter().any(|root| {
        cwd == *root || cwd.strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with('\\'))
    })
}

/// Lowercase, backslash separators, and no trailing separator.
fn normalize_dir(path: &str) -> String {
    let p = path.replace('/', "\\").to_lowercase();
    p.trim_end_matches('\\').to_string()
}

/// Drain PTY output until EOF (see `spawn` for why it must be read at all),
/// standing in for the terminal emulator this PTY doesn't have. Three duties:
///
/// **Answer cursor-position queries, for the session's whole life.** portable-pty
/// 0.9 creates every ConPTY with PSEUDOCONSOLE_INHERIT_CURSOR, so conhost's first
/// act is to emit `ESC[6n` and block every console client until the "terminal"
/// replies `ESC[<row>;<col>R` — there is no timeout. Dock terminals never notice
/// (xterm.js answers device queries), but here nothing else will: unanswered, the
/// shell never boots and the typed launch line is never read (the bug that
/// shipped). The TUI may query again later, so the responder never stops. The
/// actual position is a white lie (1;1) — nothing here lays out against it.
///
/// **Accept claude's one-time folder-trust prompt on cold start.** An untrusted
/// cwd shows "Is this a project you trust?" *before* the session starts — no
/// session, no `/usage`, no status-line report, forever (the refresh dir is
/// exactly such a fresh folder). Its default option is "Yes, I trust this
/// folder", so a single Enter accepts it the instant the prompt text appears. If
/// the dir is already trusted no prompt shows; after a startup-sized window with
/// no prompt we stop scanning and free the buffer. (Pre-seeding trust in
/// ~/.claude.json was tried and does NOT work — claude ignores an
/// externally-written `hasTrustDialogAccepted`.)
///
/// **Feed the cycle worker its two screen signals** (see `Signals`): when output
/// last arrived, and whether the `/usage` dialog has rendered. The worker has no
/// other way to know either — this thread owns the only reader.
fn drain(
    mut reader: Box<dyn Read + Send>,
    uuid: String,
    writer: SharedWriter,
    signals: Arc<Signals>,
) {
    /// The trust prompt always renders within the first moments of startup; if it
    /// hasn't appeared within this much output, the dir was already trusted.
    const TRUST_WATCH_BYTES: usize = 256 * 1024;
    // Diagnostic tee: when CLAUDEDOCK_REFRESH_TEE is set, mirror raw PTY output
    // to that file. Off in every normal run; used only to eyeball what the hidden
    // TUI is doing when a spawn misbehaves.
    let mut tee = std::env::var_os("CLAUDEDOCK_REFRESH_TEE")
        .map(|p| std::fs::File::create(p).ok())
        .unwrap_or(None);
    let mut buf = [0u8; 8 * 1024];
    let mut dsr = DsrScanner::default();
    let mut answered_once = false;
    // Rolling accumulation of early output, so the prompt is still detected when
    // it lands split across reads. Dropped once we stop watching.
    let mut tail = String::new();
    let mut watching = true;
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Some(f) = tee.as_mut() {
                    let _ = f.write_all(&buf[..n]).and_then(|()| f.flush());
                }
                let queries = dsr.scan(&buf[..n]);
                if queries > 0 {
                    let mut w = writer.lock().unwrap_or_else(|p| p.into_inner());
                    for _ in 0..queries {
                        let _ = w.write_all(DSR_ANSWER).and_then(|()| w.flush());
                    }
                    if !answered_once {
                        // First one only — a chatty TUI would flood the log.
                        logging::log(&format!("REFRESH dsr-answer session={uuid}"));
                        answered_once = true;
                    }
                }
                let text = String::from_utf8_lossy(&buf[..n]);
                signals.note_output(&text);
                if watching {
                    tail.push_str(&text);
                    if is_trust_prompt(&tail) {
                        let mut w = writer.lock().unwrap_or_else(|p| p.into_inner());
                        let _ = w.write_all(b"\r").and_then(|()| w.flush());
                        logging::log(&format!("REFRESH trust-accept session={uuid}"));
                        watching = false;
                        tail = String::new();
                    } else if tail.len() > TRUST_WATCH_BYTES {
                        // Already-trusted dir: no prompt is coming — stop scanning.
                        watching = false;
                        tail = String::new();
                    }
                }
            }
        }
    }
    logging::log(&format!("REFRESH drain-eof session={uuid}"));
}

/// Whether `s` (raw PTY bytes, ANSI escapes and all) contains claude's folder-
/// trust prompt. The prompt renders each word separated by cursor-move escapes,
/// so a contiguous phrase never matches — but its distinctive tokens each arrive
/// intact, and their co-occurrence is unique to the prompt. Kept pure for tests.
fn is_trust_prompt(s: &str) -> bool {
    s.contains("trust") && s.contains("folder")
}

/// Whether `s` (raw PTY bytes) contains the `/usage` dialog. Like the trust
/// prompt, the dialog renders each word separated by cursor-move escapes, so we
/// test for co-occurring tokens rather than a phrase. "Current" and "Resets" are
/// the plan-window block ("Current session ... Resets 8am"), which every
/// subscription account's dialog shows and idle TUI output never does. Kept pure
/// for tests.
fn is_usage_dialog(s: &str) -> bool {
    s.contains("Current") && s.contains("Resets")
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// The flags for the hidden session:
///   --model haiku                    insurance, not the mechanism: no turn is
///                                     ever requested, but if a stray keystroke
///                                     ever did submit text, this is the cheapest
///                                     model it could reach
///   --effort low                     same insurance — without it a stray submit
///                                     would inherit the user's global
///                                     `effortLevel` (e.g. xhigh) and burn
///                                     thinking tokens
///   --session-id <uuid>              known id so the watcher can hide it, and so
///                                     `confirm_usage` can recognise its reports
///   --strict-mcp-config              load no MCP servers (skip their tool defs)
///   --settings <file>                our own settings file, which turns Remote
///                                     Control off — see `REFRESH_SETTINGS_JSON`
/// There is deliberately NO trailing prompt argument: a cold start must not ask
/// the model anything. The `/usage` cycle does all the work (see
/// `run_usage_cycle`). All of these are per-session CLI overrides — none rewrite
/// the user's global defaults, so other sessions are unaffected (verified: a
/// `--model` flag leaves `~/.claude.json`'s persisted model untouched).
///
/// Four flags are deliberately ABSENT — each breaks the session or the reading,
/// so none may sneak back in:
///   --disable-slash-commands        would disable `/usage` itself, which is now
///                                    the entire mechanism.
///   --no-session-persistence        rejected outside --print ("can only be used
///                                    with --print mode") — `claude` exits at once
///                                    and no status line ever fires. We accept a
///                                    persisted transcript instead; the session is
///                                    still hidden from the UI by its --session-id.
///   --dangerously-skip-permissions  in interactive mode this pops a one-time
///                                    "accept Bypass Permissions mode" prompt whose
///                                    default is *No, exit* — it wedges the session.
///                                    Nothing here calls a tool, so we don't need it.
///   --bare                          forces API-key auth (OAuth is never read) and
///                                    skips hooks — breaks subscription auth AND the
///                                    very status line we depend on.
/// (The remaining blocker, the folder-trust prompt on an untrusted cwd, can't be
/// disabled by a flag and is accepted from the drain thread — see `drain`.)
fn claude_args(uuid: &str, settings: &Path) -> Vec<String> {
    vec![
        "--model".into(),
        "haiku".into(),
        "--effort".into(),
        "low".into(),
        "--session-id".into(),
        uuid.into(),
        "--strict-mcp-config".into(),
        "--settings".into(),
        settings.display().to_string(),
    ]
}

/// The settings file `--settings` points at, written into the refresh dir on
/// every spawn.
///
/// `disableRemoteControl` turns Remote Control off for this session only:
/// claude.ai/code, `claude remote-control`, `--remote-control`/`--rc`,
/// auto-start, and the in-session toggle. Without it the hidden session connects
/// to Remote Control on boot and shows up among your remote sessions, which is
/// noise — it exists to press `/usage`, and nothing should ever drive it from a
/// phone.
///
/// `--settings` loads this *in addition to* the user's own settings rather than
/// replacing them, so the statusLine we depend on still runs (verified: with this
/// file in place the session still reported `5h NN%`, and with it removed the
/// boot output carried `/rc` and "connecting"). Nothing is written to
/// `~/.claude/settings.json`, so every other session keeps Remote Control exactly
/// as the user configured it.
///
/// Nothing else belongs in here. `disableAllHooks` in particular is a sibling key
/// in the same schema, and it disables statusLine execution — the one channel
/// this whole module exists to use.
const REFRESH_SETTINGS_JSON: &str = "{\"disableRemoteControl\": true}\n";

/// Where that file lives — inside the refresh dir, which the app owns.
fn settings_path(cwd: &Path) -> PathBuf {
    cwd.join("claudedock-refresh-settings.json")
}

/// The command line typed into the shell to launch the session (trailing CR
/// submits it). Built from `claude_args` so the flags have one source of truth;
/// args containing spaces (a settings path under a username with a space) are
/// double-quoted.
fn launch_line(uuid: &str, settings: &Path) -> String {
    let quoted: Vec<String> = claude_args(uuid, settings)
        .into_iter()
        .map(shell_quote)
        .collect();
    format!("claude {}\r", quoted.join(" "))
}

/// Quote one arg for the shell only when it contains a space. Our values carry
/// no embedded quotes / `$` / backticks (asserted in tests), so plain
/// double-quoting is safe and there's nothing to escape.
fn shell_quote(arg: String) -> String {
    if arg.contains(' ') {
        format!("\"{arg}\"")
    } else {
        arg
    }
}

static UUID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A syntactically-valid v4 UUID for `--session-id`. It doesn't need crypto
/// randomness — only uniqueness per app run — and a real conversation's random
/// id will never collide with a time+pid+counter-derived one. Avoids pulling in
/// the `uuid` crate for this single use.
fn gen_refresh_uuid() -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    now_ms().hash(&mut h);
    std::process::id().hash(&mut h);
    UUID_COUNTER.fetch_add(1, Ordering::Relaxed).hash(&mut h);
    let a = h.finish();
    let mut h2 = DefaultHasher::new();
    a.hash(&mut h2);
    "claude-dock-refresh".hash(&mut h2);
    let b = h2.finish();
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (a >> 32) as u32,
        (a >> 16) as u16,
        (a as u16) & 0x0fff,
        0x8000u16 | ((b >> 48) as u16 & 0x3fff),
        b & 0xffff_ffff_ffff,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_cwd_matches_either_builds_refresh_folder() {
        let roots = vec![
            normalize_dir(r"C:\Users\u\AppData\Roaming\com.claudedock.dev\refresh"),
            normalize_dir(r"C:\Users\u\AppData\Roaming\com.claudedock.dev\refresh-devbuild"),
        ];
        // Case and separator style differ from the root.
        assert!(is_hidden_cwd(r"c:/users/u/appdata/roaming/com.claudedock.dev/refresh", &roots));
        assert!(is_hidden_cwd(r"C:\Users\u\AppData\Roaming\com.claudedock.dev\refresh-devbuild\", &roots));
        assert!(is_hidden_cwd(r"C:\Users\u\AppData\Roaming\com.claudedock.dev\refresh\sub", &roots));
        // A sibling whose name only starts with a root's name is not hidden.
        assert!(!is_hidden_cwd(r"C:\Users\u\AppData\Roaming\com.claudedock.dev\refresh2", &roots));
        assert!(!is_hidden_cwd(r"C:\Projects\ClaudeDock", &roots));
    }

    /// `plan` with the fixed timing knobs; tests vary only the interesting axes
    /// (liveness, a running cycle, time since last action, whether that action
    /// was answered).
    fn plan_t(has_live: bool, cycling: bool, now: i64, last_action: i64, last_confirm: i64) -> Action {
        plan(
            has_live,
            cycling,
            now,
            last_action,
            last_confirm,
            DEBOUNCE_MS,
            CONFIRM_GRACE_MS,
        )
    }

    #[test]
    fn plan_spawns_only_when_no_live_session() {
        // No live session (first press, or the previous one died) → spawn.
        assert_eq!(plan_t(false, false, 10_000, 0, 0), Action::Spawn);
        // Live, confirmed session, debounce elapsed → reuse, NEVER a second
        // spawn. This is the "not created more than once" guarantee at the
        // decision level; the state lock in `refresh_at` serializes concurrent
        // presses so the second always observes the first's session.
        assert_eq!(plan_t(true, false, 10_000, 5_000, 6_000), Action::Cycle);
    }

    #[test]
    fn plan_ignores_presses_while_a_cycle_is_running() {
        // A worker owns the input box and retries by itself; a second cycle would
        // type over the first one's `/usage`. This also keeps a long cold cycle
        // from being mistaken for a dud and respawned out from under itself.
        assert_eq!(plan_t(true, true, 10_000, 5_000, 6_000), Action::Debounced);
        assert_eq!(
            plan_t(true, true, 1_000_000, 5_000, 0),
            Action::Debounced,
            "a running cycle outranks even the grace window"
        );
        // But a dead session still respawns — cycling can't strand the feature.
        assert_eq!(plan_t(false, true, 10_000, 5_000, 0), Action::Spawn);
    }

    #[test]
    fn plan_debounces_rapid_presses_but_still_respawns_a_dead_session() {
        // Second press within the window on a live session → nothing.
        assert_eq!(plan_t(true, false, 1_000, 500, 600), Action::Debounced);
        // Exactly at the edge counts as elapsed → cycle (answered session).
        assert_eq!(plan_t(true, false, 2_000, 0, 1), Action::Cycle);
        // A dead session respawns even inside the debounce window — there's
        // nothing live to drive, so debounce can't strand the feature.
        assert_eq!(plan_t(false, false, 100, 0, 0), Action::Spawn);
    }

    #[test]
    fn plan_replaces_a_session_that_never_answers_instead_of_reusing_it() {
        // A wedged-or-dead-inside session (shell alive, claude gone) accepts
        // keystrokes forever without producing anything — the exact state that
        // used to brick the button until app restart. Spawned at t=1000 (a live
        // session always has a real action stamp), never confirmed (0), pressed
        // again past the grace window with no cycle running → replace it.
        assert_eq!(
            plan_t(true, false, 1_000 + CONFIRM_GRACE_MS + 1, 1_000, 0),
            Action::Respawn,
            "unanswered past grace must respawn"
        );
        // Same press but the reading may still be in flight → wait.
        assert_eq!(
            plan_t(true, false, 1_000 + CONFIRM_GRACE_MS - 1, 1_000, 0),
            Action::Debounced
        );
        // A confirmation from BEFORE the last action doesn't count: the session
        // worked once, then a later cycle went unanswered → still a dud.
        assert_eq!(
            plan_t(true, false, 100_000 + CONFIRM_GRACE_MS, 100_000, 50_000),
            Action::Respawn,
            "stale confirmation must not vouch for a later unanswered cycle"
        );
    }

    #[test]
    fn confirm_usage_marks_only_registered_refresh_sessions() {
        let reg = new_refresh_registry();
        reg.lock().unwrap().insert("ours".into(), 0);
        // A real (non-refresh) session's report changes nothing.
        confirm_usage(&reg, Some("someone-else"));
        confirm_usage(&reg, None);
        assert_eq!(reg.lock().unwrap().get("ours"), Some(&0));
        assert!(!reg.lock().unwrap().contains_key("someone-else"));
        // Our session's report stamps a confirmation time.
        confirm_usage(&reg, Some("ours"));
        assert!(*reg.lock().unwrap().get("ours").unwrap() > 0);
    }

    #[test]
    fn confirmed_after_only_counts_reports_newer_than_the_cycle_start() {
        let reg = new_refresh_registry();
        reg.lock().unwrap().insert("ours".into(), 500);
        // A report from before this cycle started must not end its wait — that's
        // how a stale reading would be mistaken for a fresh one.
        assert!(!confirmed_after(&reg, "ours", 1_000));
        assert!(!confirmed_after(&reg, "ours", 500), "equal is not newer");
        assert!(confirmed_after(&reg, "ours", 400));
        // An unknown session never confirms.
        assert!(!confirmed_after(&reg, "someone-else", 0));
    }

    #[test]
    fn trust_prompt_is_detected_in_raw_ansi_output() {
        // The real prompt renders each word separated by cursor-move escapes
        // (\x1b[1C); the distinctive tokens still arrive intact, so co-occurrence
        // of "trust" and "folder" identifies it.
        let raw = "\x1b[1mQuick\x1b[1Csafety\x1b[1Ccheck:\x1b[1CIs\x1b[1Cthis\x1b[1Ca\x1b[1C\
                   project\x1b[1Cyou\x1b[1Ctrust?\x1b[23;7HYes,\x1b[1CI\x1b[1Ctrust\x1b[1C\
                   this\x1b[1Cfolder";
        assert!(is_trust_prompt(raw));
        // A quiet session's status line never trips it.
        assert!(!is_trust_prompt("\x1b[?25l\u{25cf} \x1b[0m  ctx 15% \u{b7} 5h 32% \u{b7} wk 6%"));
        assert!(!is_trust_prompt(""));
    }

    #[test]
    fn usage_dialog_is_detected_in_raw_ansi_output() {
        // Captured shape: the dialog's plan-window block, words separated by
        // cursor moves exactly like the trust prompt.
        let raw = "\x1b[1mCurrent\x1b[1Csession\x1b[2C\u{2588}\u{2588}\u{2588}\x1b[0m8%\x1b[1Cused\
                   \x1b[24;3HResets\x1b[1C8am\x1b[1C(America/Phoenix)";
        assert!(is_usage_dialog(raw));
        // The idle status line and the trust prompt must NOT look like the dialog
        // — a false positive would make the worker press Esc into the input box.
        assert!(!is_usage_dialog("Haiku 4.5  ctx 0% \u{b7} 5h 7% \u{b7} wk 2%"));
        assert!(!is_usage_dialog("Is this a project you trust? Yes, I trust this folder"));
        assert!(!is_usage_dialog(""));
        // Either token alone is not enough.
        assert!(!is_usage_dialog("Current session"));
        assert!(!is_usage_dialog("Resets Sep 2"));
    }

    #[test]
    fn signals_raise_the_dialog_flag_even_when_the_render_is_split_across_reads() {
        let s = Signals::default();
        assert!(!s.dialog_seen());
        s.note_output("\x1b[1mCurrent\x1b[1Csession\x1b[2C 8% used");
        assert!(!s.dialog_seen(), "half the marker must not raise it");
        s.note_output("\x1b[24;3HResets\x1b[1C8am");
        assert!(s.dialog_seen(), "the marker completed across two reads");
        // `clear` starts a fresh observation for the next attempt.
        s.clear();
        assert!(!s.dialog_seen());
        // And the cleared window must not still be holding the old tokens.
        s.note_output("Resets 8am");
        assert!(!s.dialog_seen(), "cleared window must not re-match on one token");
    }

    #[test]
    fn signals_track_output_quiet_time() {
        let s = Signals::default();
        // No output yet reads as "quiet forever", so a session that never says
        // anything doesn't block the worker past its cap.
        assert_eq!(s.quiet_for_ms(), i64::MAX);
        s.note_output("boot noise");
        assert!(s.quiet_for_ms() < SETTLE_QUIET_MS);
    }

    /// `Write` sink that records everything for assertions, usable as the
    /// drain's `SharedWriter`.
    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<u8>>>);
    impl Write for Recorder {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn drain_answers_the_cursor_query_and_accepts_the_trust_prompt() {
        // The exact startup sequence the real session sees: conhost's inherit-
        // cursor query first (nothing else can happen until it's answered),
        // then the shell boots, then claude's trust prompt renders.
        let stream: Vec<u8> = b"\x1b[6nPowerShell banner...is this a project you \
            trust? Yes, I trust this folder"
            .to_vec();
        let rec = Recorder::default();
        let writer: SharedWriter = Arc::new(Mutex::new(Box::new(rec.clone())));
        let signals = Arc::new(Signals::default());
        drain(
            Box::new(std::io::Cursor::new(stream)),
            "test-uuid".into(),
            writer,
            signals.clone(),
        );
        let written = rec.0.lock().unwrap().clone();
        // Cursor-position report first — without it the shell never boots …
        assert!(
            written.starts_with(b"\x1b[1;1R"),
            "must answer ESC[6n with a cursor report, got {written:?}"
        );
        // … then Enter for the trust prompt.
        assert_eq!(&written[6..], b"\r", "must accept the trust prompt once");
        // Drain must also have fed the worker's signals.
        assert!(signals.quiet_for_ms() < SETTLE_QUIET_MS, "output time was recorded");
    }

    #[test]
    fn drain_raises_the_dialog_signal_but_never_types_for_it() {
        // The dialog is the worker's cue to press Esc; drain only reports it.
        let stream: Vec<u8> =
            b"\x1b[1mCurrent\x1b[1Csession 8% used\x1b[24;3HResets\x1b[1C8am".to_vec();
        let rec = Recorder::default();
        let writer: SharedWriter = Arc::new(Mutex::new(Box::new(rec.clone())));
        let signals = Arc::new(Signals::default());
        drain(
            Box::new(std::io::Cursor::new(stream)),
            "test-uuid".into(),
            writer,
            signals.clone(),
        );
        assert!(signals.dialog_seen());
        assert!(
            rec.0.lock().unwrap().is_empty(),
            "drain must not send Esc itself — the worker owns the input box"
        );
    }

    #[test]
    fn claude_args_ask_the_model_for_nothing() {
        let id = "11111111-2222-4333-8444-555555555555";
        let settings = PathBuf::from("C:/app/refresh/claudedock-refresh-settings.json");
        let args = claude_args(id, &settings);
        assert!(args.windows(2).any(|w| w == ["--session-id", id]));
        assert!(args.iter().any(|a| a == "--strict-mcp-config"));
        assert!(args
            .windows(2)
            .any(|w| w[0] == "--settings" && w[1] == settings.display().to_string()));
        // THE point of the new design: no trailing prompt argument, so a cold
        // start never runs a turn. Walk the list — every arg must be a flag, or
        // the value of the flag in front of it. A prompt would be a bare word
        // with no flag in front of it.
        const TAKES_VALUE: [&str; 4] = ["--model", "--effort", "--session-id", "--settings"];
        let mut expect_value = false;
        for a in &args {
            if expect_value {
                expect_value = false;
                continue;
            }
            assert!(
                a.starts_with("--"),
                "bare argument {a:?} — the hidden session must never be given a prompt"
            );
            expect_value = TAKES_VALUE.contains(&a.as_str());
        }
        assert!(!expect_value, "the last flag is missing its value");
        for banned in [
            // Would disable `/usage`, which is now the whole mechanism.
            "--disable-slash-commands",
            // Each of these breaks the interactive session the status line needs
            // (verified against claude 2.1.197 / 2.1.246):
            "--no-session-persistence",
            "--dangerously-skip-permissions",
            "--bare",
        ] {
            assert!(!args.iter().any(|a| a == banned), "must not pass {banned}");
        }
    }

    #[test]
    fn refresh_settings_turn_off_remote_control_and_nothing_else() {
        let v: serde_json::Value = serde_json::from_str(REFRESH_SETTINGS_JSON)
            .expect("the settings file we write must be valid JSON");
        assert_eq!(v["disableRemoteControl"], serde_json::Value::Bool(true));
        // Exactly one key. `disableAllHooks` is a sibling in the same schema and
        // would disable statusLine execution — the one channel this module needs
        // — so an accidental extra key here would silently break the feature.
        assert_eq!(
            v.as_object().map(|o| o.len()),
            Some(1),
            "only disableRemoteControl belongs in the refresh session's settings"
        );
    }

    #[test]
    fn settings_file_lives_in_the_refresh_dir_we_own() {
        let cwd = PathBuf::from("C:/app/refresh");
        let p = settings_path(&cwd);
        assert!(p.starts_with(&cwd), "must never write outside the refresh dir");
        // Never the user's own settings: those belong to every other session.
        assert_ne!(p.file_name().unwrap(), "settings.json");
    }

    #[test]
    fn launch_line_submits_and_carries_no_prompt() {
        let settings = PathBuf::from("C:/app/refresh/claudedock-refresh-settings.json");
        let line = launch_line("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", &settings);
        assert!(line.starts_with("claude "));
        assert!(line.ends_with('\r'), "the trailing CR submits the line");
        assert!(line.contains("--session-id aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"));
        assert!(line.contains("--settings C:/app/refresh/claudedock-refresh-settings.json"));
        // A settings path under a username with a space must be quoted, or the
        // shell would split it into two arguments.
        let spaced = PathBuf::from("C:/Users/Ada Lovelace/refresh/s.json");
        let line = launch_line("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", &spaced);
        assert!(line.contains("--settings \"C:/Users/Ada Lovelace/refresh/s.json\""));
    }

    #[test]
    fn generated_ids_are_valid_v4_and_unique() {
        let a = gen_refresh_uuid();
        let b = gen_refresh_uuid();
        assert!(is_uuid_v4(&a), "not a v4 uuid: {a}");
        assert!(is_uuid_v4(&b), "not a v4 uuid: {b}");
        assert_ne!(a, b, "each spawn must get a fresh id");
    }

    /// Validate the 8-4-4-4-12 hex shape, the version nibble (4) and the variant
    /// nibble (8/9/a/b) — what `claude --session-id` expects.
    fn is_uuid_v4(s: &str) -> bool {
        let parts: Vec<&str> = s.split('-').collect();
        parts.len() == 5
            && [8, 4, 4, 4, 12]
                .iter()
                .zip(&parts)
                .all(|(len, p)| p.len() == *len && p.chars().all(|c| c.is_ascii_hexdigit()))
            && parts[2].starts_with('4')
            && matches!(parts[3].chars().next(), Some('8' | '9' | 'a' | 'b'))
    }
}
