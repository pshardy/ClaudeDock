// Hidden usage-refresh session: a singleton, invisible Claude Code TUI that
// exists solely to force a fresh account-usage (5h / weekly) reading on demand.
//
// Why this exists: those numbers reach ClaudeDock ONLY through the status-line
// command, which fires on an assistant turn — and only CLI/TUI sessions invoke
// it (the VS Code extension never does). So when your active work is in the
// extension, the strip goes stale. This module lets a "refresh" button spend a
// tiny, deliberate turn to update it. It drives the *official* `claude` binary
// (no OAuth-token reuse — the token never leaves Claude Code, exactly like
// typing `claude` in a terminal), on the cheapest model, with a system prompt
// that forces a one-character reply and MCP / project context stripped, so each
// ping costs about as little quota as a real turn can.
//
// It is deliberately invisible. It runs under a `--session-id` we generate, so:
//   - it never appears in the Terminals list (it's never registered with
//     `TermManager` — this is its own minimal PTY), and
//   - it never appears in the active-sessions list (the watcher actor drops its
//     poll / hook / status by that id — see `actor::run`).
// The one thing NOT filtered is its account usage — that's the whole point, and
// usage is account-global regardless of which session reported it.
//
// Lifecycle: nothing runs until the first refresh. The first press cold-starts
// the session (which does one turn immediately via the prompt argument, so no
// "is the TUI up yet" typing race); later presses reuse it, typing a
// one-character ping to trigger another turn. It stays alive until the app exits
// (dropping the managed state kills the shell). A press while a ping is still in
// flight is debounced. The singleton is enforced by the state lock: a second
// refresh can't spawn while one is live.

use crate::logging;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, Runtime};

/// Ids of every refresh session we've spawned this run. Read by the watcher
/// actor to drop these sessions from the poll / hook / status streams (but NOT
/// from `Usage`). Written here the instant *before* we spawn, so an event can
/// never beat the filter. A set (not a single id) so a respawn's brief overlap
/// with a dead session's last poll record is still filtered.
pub type RefreshRegistry = Arc<Mutex<HashSet<String>>>;

pub fn new_refresh_registry() -> RefreshRegistry {
    Arc::new(Mutex::new(HashSet::new()))
}

/// Ignore repeat presses within this window — one ping is enough, and each is a
/// (small) real API turn against your quota.
const DEBOUNCE_MS: i64 = 2_000;

/// The single-character reply we force and the ping we send. One char is the
/// cheapest turn that still produces a status-line report.
const PING: &str = "k";
const SYSTEM_PROMPT: &str = "You are a usage probe. Reply to every message with \
     exactly the single character: k. Never use tools, never ask questions.";

/// A live refresh session. Dropping it tears down the shell (and the `claude`
/// inside), so replacing this on respawn — or clearing it at app exit — is the
/// shutdown.
struct Live {
    /// The PTY input handle — where a warm ping is typed.
    writer: Box<dyn Write + Send>,
    /// Kept so the pseudo-console stays open for the session's life.
    _master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    session_id: String,
    /// Flipped false by the waiter thread when the shell exits, so the next
    /// refresh cold-starts a replacement instead of typing into a dead pipe.
    alive: Arc<AtomicBool>,
}

impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.killer.kill();
        logging::log(&format!("REFRESH drop session={}", self.session_id));
    }
}

struct RefreshState {
    live: Option<Live>,
    /// Epoch ms of the last spawn / ping — the debounce anchor.
    last_action_ms: i64,
}

/// The managed singleton the `refresh_usage` command drives.
pub struct RefreshManager {
    state: Mutex<RefreshState>,
    registry: RefreshRegistry,
}

/// What a `refresh()` call should do, given the current session + timing. Pure
/// so the singleton guarantee ("never spawn a second live session") is
/// unit-tested without touching a real PTY.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    /// No live session (first press, or the previous one died) — cold-start one.
    Spawn,
    /// A live session exists — type a ping to force another turn.
    Ping,
    /// Too soon after the last action — do nothing.
    Debounced,
}

fn plan(has_live: bool, now_ms: i64, last_ms: i64, debounce_ms: i64) -> Action {
    if !has_live {
        // Nothing live to ping — always (re)spawn, debounce notwithstanding.
        return Action::Spawn;
    }
    if now_ms.saturating_sub(last_ms) < debounce_ms {
        return Action::Debounced;
    }
    Action::Ping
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
    /// first call, reuses it after. The reading itself arrives asynchronously via
    /// the usual status-line → `usage-update` path; this only kicks the turn off.
    /// The state lock is held across the (fast) spawn so two near-simultaneous
    /// presses can't create two sessions.
    pub fn refresh<R: Runtime>(&self, app: &AppHandle<R>) -> Result<(), String> {
        let mut st = self.lock();
        let now = now_ms();
        let has_live = st
            .live
            .as_ref()
            .is_some_and(|l| l.alive.load(Ordering::Relaxed));
        match plan(has_live, now, st.last_action_ms, DEBOUNCE_MS) {
            Action::Debounced => Ok(()),
            Action::Ping => {
                let live = st.live.as_mut().expect("has_live implies Some");
                live.writer
                    .write_all(warm_ping().as_bytes())
                    .and_then(|()| live.writer.flush())
                    .map_err(|e| format!("Couldn't ping the refresh session: {e}"))?;
                st.last_action_ms = now;
                logging::log("REFRESH ping (warm)");
                Ok(())
            }
            Action::Spawn => {
                let live = self.spawn(app)?;
                st.live = Some(live);
                st.last_action_ms = now;
                Ok(())
            }
        }
    }

    /// Cold-start the hidden session: a shell in a dedicated, config-free folder
    /// that launches `claude` with the cheapest possible turn. The initial prompt
    /// is passed as an argument, so the session does one turn (and reports usage)
    /// as soon as it's ready — no fragile readiness detection.
    fn spawn<R: Runtime>(&self, app: &AppHandle<R>) -> Result<Live, String> {
        let uuid = gen_refresh_uuid();
        // Register the id BEFORE the process can emit anything, so the watcher
        // filters its very first poll / hook / status tick.
        self.registry
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(uuid.clone());

        let cwd = refresh_dir(app)?;
        let shell = crate::term::detect_shell();
        let pair = native_pty_system()
            .openpty(PtySize { rows: 24, cols: 120, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("Couldn't open a pseudo-terminal: {e}"))?;
        let mut cmd = CommandBuilder::new(&shell);
        cmd.cwd(&cwd);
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
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("Couldn't write to the refresh terminal: {e}"))?;

        // Launch claude. The console input buffer holds the line until the shell
        // reads it, so writing right after spawn is race-free (same as dock
        // terminals). The trailing prompt arg makes it run one turn on its own.
        writer
            .write_all(launch_line(&uuid).as_bytes())
            .and_then(|()| writer.flush())
            .map_err(|e| format!("Couldn't launch the refresh session: {e}"))?;

        let alive = Arc::new(AtomicBool::new(true));
        // Drain thread: a TUI emits a lot; if we never read, the PTY buffer fills
        // and the child blocks. We discard everything — usage flows out of band
        // via the status-line hook, not this pipe.
        {
            let uuid = uuid.clone();
            std::thread::spawn(move || drain(reader, uuid));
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
        Ok(Live { writer, _master: pair.master, killer, session_id: uuid, alive })
    }
}

/// The dedicated, project-config-free folder the hidden session runs in — no
/// project CLAUDE.md / settings to load, which keeps the turn cheap. Created if
/// absent, under the app data dir.
fn refresh_dir<R: Runtime>(app: &AppHandle<R>) -> Result<std::path::PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("No app data dir: {e}"))?
        .join("refresh");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Discard PTY output until EOF (see `spawn` for why it must be read at all).
fn drain(mut reader: Box<dyn Read + Send>, uuid: String) {
    let mut buf = [0u8; 8 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
    logging::log(&format!("REFRESH drain-eof session={uuid}"));
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// The cheap flags for the hidden session — as little quota per turn as a real
/// turn can cost:
///   --model haiku                    cheapest model against the unified window
///   --effort low                     no extended thinking — WITHOUT this the
///                                     session inherits the user's global
///                                     `effortLevel` (e.g. xhigh) and burns
///                                     thinking tokens on a "reply k" turn
///   --session-id <uuid>              known id so the watcher can hide it
///   --append-system-prompt <p>       force a one-character reply (no tools)
///   --strict-mcp-config              load no MCP servers (skip their tool defs)
///   --no-session-persistence         leave no transcript behind
///   --dangerously-skip-permissions   no trust / permission prompt can wedge it —
///                                     safe here because the forced reply never
///                                     calls a tool
/// The trailing arg is the initial prompt, so a cold start does one turn itself.
/// All of these are per-session CLI overrides — none rewrite the user's global
/// defaults, so other sessions are unaffected (verified: a `--model` flag leaves
/// `~/.claude.json`'s persisted model untouched).
/// NOTE: deliberately NOT `--bare` — that forces API-key auth (OAuth is never
/// read) and skips hooks, which would break subscription auth AND the very
/// status line we depend on.
fn claude_args(uuid: &str) -> Vec<String> {
    vec![
        "--model".into(),
        "haiku".into(),
        "--effort".into(),
        "low".into(),
        "--session-id".into(),
        uuid.into(),
        "--append-system-prompt".into(),
        SYSTEM_PROMPT.into(),
        "--strict-mcp-config".into(),
        "--no-session-persistence".into(),
        "--dangerously-skip-permissions".into(),
        PING.into(),
    ]
}

/// The command line typed into the shell to launch the session (trailing CR
/// submits it). Built from `claude_args` so the flags have one source of truth;
/// args containing spaces (the system prompt) are double-quoted.
fn launch_line(uuid: &str) -> String {
    let quoted: Vec<String> = claude_args(uuid).into_iter().map(shell_quote).collect();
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

/// A warm ping: one char + CR, typed into the already-running TUI.
fn warm_ping() -> String {
    format!("{PING}\r")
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
    fn plan_spawns_only_when_no_live_session() {
        // No live session (first press, or the previous one died) → spawn.
        assert_eq!(plan(false, 10_000, 0, DEBOUNCE_MS), Action::Spawn);
        // Live session, debounce elapsed → reuse (ping), NEVER a second spawn.
        // This is the "not created more than once" guarantee at the decision
        // level; the state lock in `refresh` serializes concurrent presses so
        // the second one always observes the first's live session here.
        assert_eq!(plan(true, 10_000, 0, DEBOUNCE_MS), Action::Ping);
    }

    #[test]
    fn plan_debounces_rapid_presses_but_still_respawns_a_dead_session() {
        // Second press within the window on a live session → nothing (avoids a
        // redundant turn / redundant quota).
        assert_eq!(plan(true, 1_000, 500, DEBOUNCE_MS), Action::Debounced);
        // Exactly at the edge counts as elapsed → ping.
        assert_eq!(plan(true, 2_000, 0, DEBOUNCE_MS), Action::Ping);
        // A dead session respawns even inside the debounce window — there's
        // nothing live to ping, so debounce can't strand the feature.
        assert_eq!(plan(false, 100, 0, DEBOUNCE_MS), Action::Spawn);
    }

    #[test]
    fn claude_args_are_the_cheap_flags_and_not_bare() {
        let id = "11111111-2222-4333-8444-555555555555";
        let args = claude_args(id);
        assert!(args.windows(2).any(|w| w == ["--model", "haiku"]));
        // Low effort so a "reply k" turn spends no extended-thinking tokens —
        // without it the session inherits the user's global effortLevel default.
        assert!(args.windows(2).any(|w| w == ["--effort", "low"]));
        assert!(args.windows(2).any(|w| w == ["--session-id", id]));
        assert!(args.iter().any(|a| a == "--strict-mcp-config"));
        assert!(args.iter().any(|a| a == "--no-session-persistence"));
        assert!(args.iter().any(|a| a == "--dangerously-skip-permissions"));
        // The initial prompt is the last arg, so a cold start turns on its own.
        assert_eq!(args.last().unwrap(), PING);
        // --bare would force API-key auth and skip the status-line hook, so it
        // must never sneak in.
        assert!(!args.iter().any(|a| a == "--bare"));
    }

    #[test]
    fn launch_line_quotes_the_system_prompt_and_submits() {
        let line = launch_line("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee");
        assert!(line.starts_with("claude "));
        assert!(line.ends_with('\r'), "the trailing CR submits the line");
        assert!(line.contains("--session-id aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"));
        // The system prompt has spaces → it must be one quoted arg.
        assert!(line.contains(&format!("--append-system-prompt \"{SYSTEM_PROMPT}\"")));
        // Nothing in the prompt could break out of the typed, double-quoted arg.
        assert!(!SYSTEM_PROMPT.contains('"'));
        assert!(!SYSTEM_PROMPT.contains('\n'));
        assert!(!SYSTEM_PROMPT.contains('$'));
        assert!(!SYSTEM_PROMPT.contains('`'));
    }

    #[test]
    fn warm_ping_is_one_char_plus_return() {
        assert_eq!(warm_ping(), "k\r");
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
