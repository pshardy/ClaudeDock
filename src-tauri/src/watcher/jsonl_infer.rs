// Tertiary detection channel: infer Busy/Idle from a session's transcript JSONL.
//
// Why this exists: `entrypoint:"cli"` sessions write a `status`
// field to sessions/*.json, and the poll layer reads it directly — that's the
// signal Rider's integrated-terminal sessions ride on (Rider has no Claude
// integration, so its sessions are plain CLI sessions). But
// `claude-vscode` sessions (and Desktop/SDK) may not write `status`, and some
// values don't settle the activity (see `Activity::from_status`). The poll layer
// can only call those sessions `Unknown`. Without this channel an IDE-hosted VS Code session is
// stuck at `Unknown` until a hook happens to fire.
//
// This recovers the same busy/idle signal CLI sessions get for free, from a
// different file: the session's transcript. The last *assistant* record's
// `stop_reason` says whether Claude is mid-work (`tool_use` — including a
// running subagent, which is a `Task` tool call) or done (`end_turn` /
// `stop_sequence`). The derived activity is fed into the SAME fusion slot the
// `status` field uses, so a VS Code session ends up behaving just like a
// Rider/CLI session: pull-based Busy/Idle, with the Notification hook still
// supplying `Waiting` when Claude blocks on the user.
//
// Cost control (the plan's "do NOT tail JSONL globally"): the watcher only
// calls this for sessions whose `status` is missing or unclear, and for ones
// whose turn ended (to find background work). We read just the file tail, and
// results are cached by mtime so an unchanged transcript costs a single stat.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::Activity;

/// How much of the transcript tail to read. Must comfortably reach back past a
/// post-`/compact` block (a `compact_boundary` plus the re-injected summary and
/// attachment records — ~100 KB observed) to the boundary itself, so keep this
/// generous. Reads are seek-based and mtime-cached, so a large window is cheap
/// even on a multi-GB transcript.
const TAIL_BYTES: u64 = 256 * 1024;

/// Minimum gap between full project-dir scans for a session whose transcript the
/// fast path can't find. The cheap fast-path guess still runs every cycle, so a
/// transcript that appears at the expected path is still picked up within one
/// poll; this only throttles the directory walk for sessions that never resolve
/// (SDK sessions, or stale/duplicate session files with no transcript).
const SCAN_RETRY: Duration = Duration::from_secs(30);

/// How often to re-read a session's transcript tail just for its `aiTitle`.
/// Titles change slowly (Claude Code regenerates one every few turns), so a
/// per-poll read — which a busy session's ever-changing mtime would otherwise
/// force — is pure waste. This throttle keeps the title cost at ~one tail read
/// per session per interval, independent of how hot the transcript is, so the
/// "do NOT tail JSONL globally" rule still holds even though *every* session
/// (busy CLI/dock included, which the activity path skips) needs a title.
const TITLE_REFRESH: Duration = Duration::from_secs(30);

/// Resolves + caches each session's transcript path and the last mtime we
/// inferred from, so an unchanged transcript costs one `stat`. One instance per
/// poll thread (single-threaded use — no locking needed).
pub struct Inferencer {
    projects_dir: PathBuf,
    /// session_id -> resolved transcript path (stable for a session's life).
    paths: HashMap<String, PathBuf>,
    /// session_id -> (mtime_ms, activity, background scan) from the last read,
    /// to skip re-reads. The background scan rides the same cache slot so the
    /// poll loop's idle-session background check costs one stat on an unchanged
    /// file. It is compared with the clock on every use, because a scheduled
    /// wakeup can expire while the file stays unchanged.
    cache: HashMap<String, (i64, Activity, BgScan)>,
    /// session_id -> when we last ran the full project-dir scan for it, to
    /// throttle re-scans of sessions the fast path can't resolve.
    last_scan: HashMap<String, Instant>,
    /// session_id -> (when we last read its title, the title we found). Time-
    /// throttled by `TITLE_REFRESH`, separate from the activity cache: the title
    /// is wanted for *every* session (the activity path skips busy CLI/dock ones),
    /// but only occasionally, so it can't ride the per-cycle activity reads.
    titles: HashMap<String, (Instant, Option<String>)>,
}

impl Inferencer {
    pub fn new(projects_dir: PathBuf) -> Self {
        Inferencer {
            projects_dir,
            paths: HashMap::new(),
            cache: HashMap::new(),
            last_scan: HashMap::new(),
            titles: HashMap::new(),
        }
    }

    /// The session's current conversation title — the latest `aiTitle` record in
    /// its transcript tail — or `None` until Claude Code has generated one. Read
    /// throttled (see `TITLE_REFRESH`): between reads the cached value is returned.
    /// A read that momentarily finds no title keeps the last one we had: Claude
    /// Code never clears a title, so a `None` here only means it scrolled past the
    /// tail window this once, and holding the prior value avoids a name flicker.
    pub fn title(&mut self, session_id: &str, cwd: &str) -> Option<String> {
        if let Some((at, title)) = self.titles.get(session_id) {
            if at.elapsed() < TITLE_REFRESH {
                return title.clone();
            }
        }
        let prev = self.titles.get(session_id).and_then(|(_, t)| t.clone());
        let found = self
            .resolve(session_id, cwd)
            .and_then(|p| read_tail_text(&p))
            .and_then(|text| extract_ai_title(&text.lines().collect::<Vec<_>>()));
        let title = found.or(prev);
        self.titles
            .insert(session_id.to_string(), (Instant::now(), title.clone()));
        title
    }

    /// Analyze a session's transcript: `(activity, bg_outstanding, mtime_ms)`, or
    /// `None` if there's no transcript yet or no decisive record in the tail. `cwd`
    /// seeds the fast-path directory guess; `session_id` is the file stem and the
    /// unique key for the robust fallback scan. The returned `mtime_ms` is used as
    /// the activity's timestamp so it fuses against hook timestamps correctly.
    /// `bg_outstanding` is true when the tail shows a background task launched but
    /// not yet finished — the poll loop turns an otherwise-`Idle` session into
    /// `Background` from this.
    pub fn analyze(&mut self, session_id: &str, cwd: &str) -> Option<(Activity, bool, i64)> {
        let path = self.resolve(session_id, cwd)?;
        let mtime = mtime_ms(&path)?;
        // Unchanged since we last looked → reuse the cached classification.
        if let Some((cached_mtime, act, bg)) = self.cache.get(session_id) {
            if *cached_mtime == mtime {
                return Some((act.clone(), bg.outstanding(now_ms()), mtime));
            }
        }
        let (activity, bg) = read_tail(&path)?;
        self.cache
            .insert(session_id.to_string(), (mtime, activity.clone(), bg));
        Some((activity, bg.outstanding(now_ms()), mtime))
    }

    /// Drop cached state for sessions no longer present, so the maps don't grow
    /// unbounded over a long-running app. Called by the poll loop each cycle with
    /// the currently-alive session ids.
    pub fn retain_alive(&mut self, alive: &std::collections::HashSet<String>) {
        self.paths.retain(|id, _| alive.contains(id));
        self.cache.retain(|id, _| alive.contains(id));
        self.last_scan.retain(|id, _| alive.contains(id));
        self.titles.retain(|id, _| alive.contains(id));
    }

    /// Resolve the transcript path, caching it. Fast path (every cycle): derive
    /// the encoded project-dir name from `cwd` — one `is_file`. Fallback
    /// (throttled): scan project dirs for `<session_id>.jsonl` (the UUID is
    /// globally unique), which sidesteps any cwd-encoding or drive-letter-case
    /// quirk but costs a directory walk, so we retry it at most every `SCAN_RETRY`.
    fn resolve(&mut self, session_id: &str, cwd: &str) -> Option<PathBuf> {
        if let Some(p) = self.paths.get(session_id) {
            if p.is_file() {
                return Some(p.clone());
            }
        }
        let file = format!("{session_id}.jsonl");
        let guess = self.projects_dir.join(encode_cwd(cwd)).join(&file);
        if guess.is_file() {
            self.paths.insert(session_id.to_string(), guess.clone());
            return Some(guess);
        }
        // Fast path missed. Only walk the project dirs if we haven't recently.
        let due = self
            .last_scan
            .get(session_id)
            .map(|t| t.elapsed() >= SCAN_RETRY)
            .unwrap_or(true);
        if !due {
            return None;
        }
        self.last_scan.insert(session_id.to_string(), Instant::now());
        let found = scan_for_file(&self.projects_dir, &file);
        if let Some(p) = &found {
            self.paths.insert(session_id.to_string(), p.clone());
        }
        found
    }
}

/// Claude's project-dir encoding: every non-alphanumeric character becomes `-`.
/// Matches the directories Claude Code creates, for example
/// `d:\Dev\My Projects\WebApp` -> `d--Dev-My-Projects-WebApp`
/// and `...\worktrees\feature-a-5.8\project` -> `...-worktrees-feature-a-5-8-project`
/// (note `.` and spaces collapse to `-` too). Drive-letter case is preserved as
/// it appears in `cwd`; the fallback scan covers the rare case mismatch.
fn encode_cwd(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Does a transcript for `session_id` (a session that ran in `cwd`) exist under
/// `projects_dir`? Stateless sibling of `Inferencer::resolve` — fast path by
/// encoded cwd, then a scan by the globally-unique id. Used to gate a
/// `claude --resume <id>` launch: a conversation that's been cleaned up should
/// degrade to a fresh `claude` rather than a `--resume` that errors in the shell.
pub(crate) fn transcript_exists(projects_dir: &Path, session_id: &str, cwd: &str) -> bool {
    let file = format!("{session_id}.jsonl");
    projects_dir.join(encode_cwd(cwd)).join(&file).is_file()
        || scan_for_file(projects_dir, &file).is_some()
}

/// Returns the transcript path for `session_id`, a session that ran in `cwd`.
/// The fast path checks `projects_dir/<encoded cwd>/<session_id>.jsonl`. When
/// that file is absent and `allow_scan` is true, every project folder is
/// checked for the session id instead. The scan costs a directory walk, so a
/// caller that runs every second throttles it.
pub(crate) fn locate_transcript(
    projects_dir: &Path,
    session_id: &str,
    cwd: &str,
    allow_scan: bool,
) -> Option<PathBuf> {
    let file = format!("{session_id}.jsonl");
    let guess = projects_dir.join(encode_cwd(cwd)).join(&file);
    if guess.is_file() {
        return Some(guess);
    }
    if allow_scan {
        scan_for_file(projects_dir, &file)
    } else {
        None
    }
}

/// Find `<file>` directly inside any immediate subdirectory of `projects_dir`.
fn scan_for_file(projects_dir: &Path, file: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(projects_dir).ok()?.flatten() {
        let candidate = entry.path().join(file);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// File modification time as epoch milliseconds (same unit as hook timestamps).
pub(crate) fn mtime_ms(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(dur.as_millis() as i64)
}

/// Read the file tail as text, with the partial leading line (left over from a
/// mid-file seek) already dropped. Returns `None` only on I/O error. Reads bytes
/// (not `read_to_string`): a tail offset can split a multi-byte UTF-8 char, which
/// `read_to_string` rejects; `from_utf8_lossy` tolerates it, and the partial
/// leading line is discarded anyway.
fn read_tail_text(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if start == 0 {
        return Some(text);
    }
    // Started mid-file → the first line is a partial record; drop it.
    match text.find('\n') {
        Some(i) => Some(text[i + 1..].to_string()),
        None => Some(String::new()),
    }
}

/// Read the tail and return `(activity, bg_outstanding)` — the displayed-state
/// classification plus whether a background task is still running. `None` only
/// when the tail holds no decisive activity record (honestly Unknown — never a
/// guess); the background bit is meaningless without an activity, so it rides
/// the same `Option`.
fn read_tail(path: &Path) -> Option<(Activity, BgScan)> {
    let text = read_tail_text(path)?;
    let lines: Vec<&str> = text.lines().collect();
    let bg = scan_background(&lines);
    let activity = classify_activity(&lines)?;
    Some((activity, bg))
}

/// The background work a transcript tail shows, as `scan_background` reads it.
/// Tasks without a time limit are a plain flag. Monitors and the wakeup are kept
/// as times, because they expire on their own without a transcript write, so
/// the cached scan must be compared with the clock each time it is used (see
/// `outstanding`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BgScan {
    /// At least one background shell command or agent was launched and has not
    /// finished. Monitors are counted in `monitor_until` instead.
    tasks: bool,
    /// The latest time limit among the Monitors still running, epoch ms, or
    /// `None` when none is running. A Monitor's limit is its launch time plus
    /// its `timeoutMs`.
    monitor_until: Option<i64>,
    /// When the session's last `ScheduleWakeup` will re-invoke it, epoch ms, or
    /// `None` when no wakeup is set or the last one was cancelled.
    wakeup_at: Option<i64>,
}

impl BgScan {
    /// Whether Claude will be re-invoked without the user at `now_ms`: a task is
    /// still running, a Monitor is within its time limit, or a scheduled wakeup
    /// has not fired yet.
    pub(crate) fn outstanding(&self, now_ms: i64) -> bool {
        self.tasks
            || self.monitor_until.is_some_and(|t| t > now_ms)
            || self.wakeup_at.is_some_and(|t| t > now_ms)
    }
}

/// Reads which background work the tail shows. A session whose turn ended with
/// any of it is waiting on that work, not on the user. Claude Code records each
/// kind differently:
///
/// | Kind | Launch (`toolUseResult`) | Finish |
/// |---|---|---|
/// | Background shell command | `backgroundTaskId` | notification with a final status |
/// | Background agent | `status: "async_launched"` with `agentId` | notification with a final status |
/// | Monitor | `taskId` with `timeoutMs`, `persistent: false` | notification with a final status, or a "Monitor expired" event |
/// | MCP tool call moved to the background | `toolUseResult` is a list of text blocks; the first says "MCP tool … moved to the background as task <id>" | notification with a final status |
/// | Any of these, stopped | | `TaskStop` result naming its `task_id` |
/// | Scheduled wakeup | `scheduledFor` (epoch ms) | the time passes, or a later result has `stopped: true` |
///
/// A final status is `completed`, `failed`, `killed` or `stopped`. Claude Code
/// writes `stopped` when a resumed session finds a task that the previous
/// process left unfinished. A `running` notification or an ordinary Monitor
/// event is interim output, so it does not end the task. A persistent Monitor
/// lasts the whole session, so it never counts: it would hide every finished
/// turn.
///
/// Limits:
/// - A task stopped from the tasks UI leaves no record in the transcript. A
///   Monitor still ends at its time limit, read from the launch record's
///   `timestamp`. A shell command or agent stopped that way keeps the session
///   in `Background` until its launch scrolls out of the tail.
/// - The scan only sees the tail window, so a launch that scrolled out of it is
///   not counted. That errs toward showing a turn as finished, which costs at
///   most a stray toast.
fn scan_background(lines: &[&str]) -> BgScan {
    use std::collections::HashSet;
    let mut launched: HashSet<String> = HashSet::new();
    let mut finished: HashSet<String> = HashSet::new();
    // Monitor id to its time limit (epoch ms), `None` when the launch record has
    // no readable timestamp. Such a Monitor counts like a task with no limit.
    let mut monitors: HashMap<String, Option<i64>> = HashMap::new();
    let mut wakeup_at: Option<i64> = None;
    for line in lines {
        if let Some(id) = between(line, "\"backgroundTaskId\":\"", "\"") {
            launched.insert(id.to_string());
        }
        // Each notification record carries one task-id and at most one status.
        if line.contains("task-notification") {
            if let Some(id) = between(line, "<task-id>", "</task-id>") {
                let status = between(line, "<status>", "</status>");
                if matches!(status, Some("completed" | "failed" | "killed" | "stopped"))
                    || line.contains("Monitor expired")
                {
                    finished.insert(id.to_string());
                }
            }
        }
        // A slow MCP tool call is moved to the background after a while. Its
        // result names the task only in text, so the text is parsed. The JSON
        // must be parsed first: the phrase alone could be quoted anywhere, for
        // example in a message that discusses it.
        if line.contains("\"toolUseResult\":[") && line.contains("moved to the background as task ") {
            if let Some(id) = mcp_background_task(line) {
                launched.insert(id);
            }
        }
        // The other launch and stop records are told apart by their
        // `toolUseResult` fields. Most lines carry none of these keys, so a
        // substring check runs first and only the rest are parsed.
        if line.contains("\"toolUseResult\"")
            && (line.contains("\"async_launched\"")
                || line.contains("\"timeoutMs\"")
                || line.contains("\"task_id\"")
                || line.contains("\"scheduledFor\""))
        {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                continue;
            };
            let Some(r) = v.get("toolUseResult") else { continue };
            let str_of = |k: &str| r.get(k).and_then(|x| x.as_str()).map(str::to_string);
            if r.get("status").and_then(|s| s.as_str()) == Some("async_launched") {
                if let Some(id) = str_of("agentId") {
                    launched.insert(id);
                }
            } else if r.get("timeoutMs").is_some() {
                let persistent = r.get("persistent").and_then(|p| p.as_bool()) == Some(true);
                if let (Some(id), false) = (str_of("taskId"), persistent) {
                    let started = v
                        .get("timestamp")
                        .and_then(|t| t.as_str())
                        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                        .map(|t| t.timestamp_millis());
                    let timeout = r.get("timeoutMs").and_then(|t| t.as_i64());
                    let until = started.zip(timeout).map(|(s, t)| s + t);
                    monitors.insert(id, until);
                }
            } else if let Some(id) = str_of("task_id") {
                finished.insert(id);
            } else if let Some(at) = r.get("scheduledFor").and_then(|s| s.as_i64()) {
                let stopped = r.get("stopped").and_then(|s| s.as_bool()) == Some(true);
                wakeup_at = (!stopped && at > 0).then_some(at);
            }
        }
    }
    let running_monitors = monitors.iter().filter(|(id, _)| !finished.contains(*id));
    let mut monitor_until: Option<i64> = None;
    let mut unlimited_monitor = false;
    for (_, until) in running_monitors {
        match until {
            Some(t) => monitor_until = Some(monitor_until.map_or(*t, |m| m.max(*t))),
            None => unlimited_monitor = true,
        }
    }
    BgScan {
        tasks: unlimited_monitor || launched.iter().any(|id| !finished.contains(id)),
        monitor_until,
        wakeup_at,
    }
}

/// The task id from a transcript line whose `toolUseResult` says an MCP tool
/// call was moved to the background, or `None` for any other line. The first
/// text block must start with "MCP tool ", so a tool result that merely quotes
/// the phrase does not count.
fn mcp_background_task(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let text = v.get("toolUseResult")?.as_array()?.first()?.get("text")?.as_str()?;
    if !text.starts_with("MCP tool ") {
        return None;
    }
    let rest = &text[text.find("moved to the background as task ")? + 32..];
    let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    (!id.is_empty()).then_some(id)
}

/// The current time as epoch milliseconds, the unit `BgScan::outstanding` takes.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The substring of `s` between the first `start` marker and the next `end`
/// after it, or `None` if either is absent. Used for the cheap id/status pulls
/// above — the markers are unambiguous and the values (task ids, statuses) hold
/// no `"`/`<`, so this is reliable without pulling in a regex dependency.
fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let from = s.find(start)? + start.len();
    let rest = &s[from..];
    let to = rest.find(end)?;
    Some(&rest[..to])
}

/// Whether a session has a background task still running, read straight from its
/// transcript at `path`. Stateless sibling of `Inferencer::analyze` for the hook
/// path: the `Stop` hook carries `transcript_path`, so the ipc layer can decide
/// at the exact turn-end instant (no wait for the next poll) whether the
/// finishing turn left a background task behind. `false` on any I/O error.
pub(crate) fn outstanding_background(path: &Path) -> bool {
    match read_tail_text(path) {
        Some(text) => scan_background(&text.lines().collect::<Vec<_>>()).outstanding(now_ms()),
        None => false,
    }
}

/// The most recent `aiTitle` in the tail — Claude Code's auto-generated
/// conversation title, which it rewrites into the transcript every few turns (so
/// the last occurrence is the current one). Scanned back-to-front and returned on
/// the first title record found. `None` when the tail holds no `ai-title` record
/// (a brand-new conversation, before Claude Code generates the first title).
fn extract_ai_title(lines: &[&str]) -> Option<String> {
    for line in lines.iter().rev() {
        let line = line.trim();
        // Cheap substring gate before the JSON parse — most records aren't titles.
        if line.is_empty() || !line.contains("ai-title") {
            continue;
        }
        let v: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if v.get("type").and_then(|t| t.as_str()) != Some("ai-title") {
            continue;
        }
        if let Some(t) = v.get("aiTitle").and_then(|s| s.as_str()) {
            let t = t.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

/// Classify the displayed activity from the last *meaningful* record. We scan
/// backwards past records that assert nothing (metadata: last-prompt, ai-title,
/// mode, attachments, ...) and decide on the first one that does:
///   - `assistant` → Busy if it has a `tool_use` block (Waiting if that tool
///     blocks for you), else classify by `stop_reason`; a newer `user` record (a
///     fresh prompt or tool_result) overrides to Busy. We key on the block, not
///     `stop_reason`, because the VS Code extension splits a message into one
///     record per content block and labels tool calls `end_turn` — so the tail
///     is unreliable for "done", and only "working" can be read from it directly.
///   - `system`/`compact_boundary` reached before any `assistant` → Idle. After
///     `/compact` the transcript ends with the boundary plus re-injected summary
///     and `user` records; those are context, not a pending prompt, so the
///     session is awaiting your input. (If Claude were already answering
///     post-compact, its assistant record would be newer and returned first.)
///   - `user` (with no assistant/boundary yet) → Busy: the prompt you just
///     submitted lands before Claude's first assistant record, so keying on it
///     makes "Working" appear within a poll cycle instead of lagging.
///
/// Returns `None` (honestly Unknown — never a guess) if nothing decisive is in
/// the tail.
fn classify_activity(lines: &[&str]) -> Option<Activity> {
    let mut trailing_user = false;
    for line in lines.iter().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let v: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            // Truncated final line (a record mid-append) or non-JSON — skip it.
            Err(_) => continue,
        };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("assistant") => {
                if trailing_user {
                    return Some(Activity::Busy);
                }
                // Classify by content blocks, not `stop_reason`. VS Code writes one
                // record per block (thinking / text / tool_use), each carrying the
                // *message's* stop_reason — and tool-invoking records are often
                // labelled `end_turn`, so trusting stop_reason misreads active tool
                // work as Idle and flaps the state. A blocking tool (a question /
                // plan approval) is Waiting; any other tool_use block means work
                // continues (Busy); only a tool-less record falls back to stop_reason.
                if assistant_awaits_user(&v) {
                    return Some(Activity::Waiting);
                }
                if assistant_has_tool_use(&v) {
                    return Some(Activity::Busy);
                }
                let stop_reason = v
                    .get("message")
                    .and_then(|m| m.get("stop_reason"))
                    .and_then(|s| s.as_str());
                return Some(classify(stop_reason));
            }
            Some("system")
                if v.get("subtype").and_then(|s| s.as_str()) == Some("compact_boundary") =>
            {
                return Some(Activity::Idle);
            }
            Some("user") => trailing_user = true,
            // Metadata / attachments / other system records — assert nothing.
            _ => continue,
        }
    }
    // Only user record(s) and nothing else (a fresh session's first prompt).
    if trailing_user {
        Some(Activity::Busy)
    } else {
        None
    }
}

/// True if the assistant record contains any `tool_use` content block — i.e.
/// Claude is invoking a tool, so work continues regardless of `stop_reason`.
fn assistant_has_tool_use(v: &serde_json::Value) -> bool {
    v.get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
        .is_some_and(|blocks| {
            blocks
                .iter()
                .any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
        })
}

/// True if the assistant record's content includes a `tool_use` for a tool that
/// blocks for the user (see `super::BLOCKING_TOOLS`, shared with the `PreToolUse`
/// hook mapping so push and pull agree).
fn assistant_awaits_user(v: &serde_json::Value) -> bool {
    let Some(blocks) = v
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
    else {
        return false;
    };
    blocks.iter().any(|b| {
        b.get("type").and_then(|t| t.as_str()) == Some("tool_use")
            && b.get("name")
                .and_then(|n| n.as_str())
                .is_some_and(|name| super::BLOCKING_TOOLS.contains(&name))
    })
}

/// Map an assistant record's `stop_reason` to an activity.
fn classify(stop_reason: Option<&str>) -> Activity {
    match stop_reason {
        // Mid-work: calling a tool (covers a running subagent — a `Task` call).
        Some("tool_use") => Activity::Busy,
        // Turn finished — awaiting the user (Waiting, if applicable, comes from
        // the Notification hook, which out-prioritizes this on equal timestamps).
        Some("end_turn") | Some("stop_sequence") | Some("max_tokens") => Activity::Idle,
        // Record present but no stop_reason yet → still streaming → working.
        None => Activity::Busy,
        // An unrecognized future reason — treat as in-progress rather than guess
        // "done"; a stale Busy is corrected by the next record or a Stop hook.
        Some(_) => Activity::Busy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// The activity half of `read_tail`, for the classification tests below
    /// (which predate the background bit and only care about the state).
    fn act(path: &Path) -> Option<Activity> {
        read_tail(path).map(|(a, _)| a)
    }

    #[test]
    fn encode_cwd_matches_claude_layout() {
        assert_eq!(encode_cwd(r"d:\Dev\My Projects\WebApp"), "d--Dev-My-Projects-WebApp");
        assert_eq!(encode_cwd(r"C:\Projects\ClaudeDock"), "C--Projects-ClaudeDock");
        assert_eq!(
            encode_cwd(r"D:\Dev\SampleApp\worktrees\feature-a-5.8\project"),
            "D--Dev-SampleApp-worktrees-feature-a-5-8-project"
        );
    }

    #[test]
    fn transcript_exists_via_fast_path_and_scan() {
        let root =
            std::env::temp_dir().join(format!("cd-jsonl-exists-{}", std::process::id()));
        let cwd = r"C:\Projects\ClaudeDock";
        let id = "11111111-2222-3333-4444-555555555555";
        let encoded = root.join(encode_cwd(cwd));
        std::fs::create_dir_all(&encoded).unwrap();

        // Nothing on disk yet → no resume.
        assert!(!transcript_exists(&root, id, cwd));

        // Fast path: file under the encoded-cwd dir.
        std::fs::write(encoded.join(format!("{id}.jsonl")), b"{}").unwrap();
        assert!(transcript_exists(&root, id, cwd));

        // Fallback scan: same id under a differently-named project dir (e.g. a
        // drive-letter-case mismatch) is still found by the unique id.
        let other = root.join("c--Projects-ClaudeDock");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join(format!("{id}.jsonl")), b"{}").unwrap();
        assert!(transcript_exists(&root, id, r"d:\Other\Path"));

        // A different id is absent.
        assert!(!transcript_exists(&root, "no-such-id", cwd));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn extract_ai_title_takes_the_last_record_and_ignores_others() {
        // No title record yet → None (a fresh conversation).
        let none = [r#"{"type":"assistant","message":{}}"#, r#"{"type":"user"}"#];
        assert_eq!(extract_ai_title(&none), None);

        // The latest title wins (Claude Code rewrites it as the chat evolves), and
        // unparseable / unrelated lines around it are skipped, not fatal.
        let lines = [
            r#"{"type":"ai-title","aiTitle":"Initial guess"}"#,
            r#"{"type":"assistant","message":{"stop_reason":"end_turn"}}"#,
            r#"{ truncated mid-write"#,
            r#"{"type":"ai-title","aiTitle":"Add dynamic naming for terminals and sessions"}"#,
            r#"{"type":"user","message":{"content":[]}}"#,
        ];
        assert_eq!(
            extract_ai_title(&lines).as_deref(),
            Some("Add dynamic naming for terminals and sessions")
        );

        // A blank title is treated as absent.
        let blank = [r#"{"type":"ai-title","aiTitle":"   "}"#];
        assert_eq!(extract_ai_title(&blank), None);
    }

    #[test]
    fn classify_stop_reasons() {
        assert_eq!(classify(Some("tool_use")), Activity::Busy);
        assert_eq!(classify(Some("end_turn")), Activity::Idle);
        assert_eq!(classify(Some("stop_sequence")), Activity::Idle);
        assert_eq!(classify(None), Activity::Busy);
    }

    /// The real-world shape: the tail ends in metadata + a user tool_result after
    /// the last assistant record. We must skip those and read the assistant.
    #[test]
    fn tail_skips_metadata_and_reads_last_assistant() {
        let dir = std::env::temp_dir().join(format!("cd-jsonl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let mut f = File::create(&path).unwrap();
        // Last assistant says end_turn, then only metadata/user records follow.
        writeln!(f, r#"{{"type":"assistant","message":{{"role":"assistant","stop_reason":"tool_use","content":[]}}}}"#).unwrap();
        writeln!(f, r#"{{"type":"user","message":{{"role":"user","content":[]}}}}"#).unwrap();
        writeln!(f, r#"{{"type":"assistant","message":{{"role":"assistant","stop_reason":"end_turn","content":[]}}}}"#).unwrap();
        writeln!(f, r#"{{"type":"last-prompt"}}"#).unwrap();
        writeln!(f, r#"{{"type":"ai-title"}}"#).unwrap();
        f.flush().unwrap();
        assert_eq!(act(&path), Some(Activity::Idle));

        // Append a fresh tool_use turn → now Busy.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, r#"{{"type":"assistant","message":{{"role":"assistant","stop_reason":"tool_use","content":[]}}}}"#).unwrap();
        f.flush().unwrap();
        assert_eq!(act(&path), Some(Activity::Busy));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The lag fix: a just-submitted prompt lands as a trailing `user` record
    /// before Claude's first assistant record. We must read that as Busy so
    /// "Working" shows up promptly, not only once Claude starts emitting tokens.
    #[test]
    fn tail_reads_trailing_user_record_as_busy() {
        let dir = std::env::temp_dir().join(format!("cd-jsonl-user-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let mut f = File::create(&path).unwrap();
        // Previous turn finished, then the user submitted a new prompt.
        writeln!(f, r#"{{"type":"assistant","message":{{"role":"assistant","stop_reason":"end_turn","content":[]}}}}"#).unwrap();
        writeln!(f, r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text"}}]}}}}"#).unwrap();
        f.flush().unwrap();
        assert_eq!(act(&path), Some(Activity::Busy));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pending question (AskUserQuestion) or plan approval reads as Waiting so
    /// it prompts you, even though stop_reason is `tool_use`. A normal tool stays
    /// Busy, and an answered question (trailing tool_result) resumes to Busy.
    #[test]
    fn tail_reads_pending_question_as_waiting() {
        let dir = std::env::temp_dir().join(format!("cd-jsonl-q-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");

        let ask = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","name":"AskUserQuestion","input":{}}]}}"#;
        let bash = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","name":"Bash","input":{}}]}}"#;
        let answer = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result"}]}}"#;

        std::fs::write(&path, format!("{ask}\n")).unwrap();
        assert_eq!(act(&path), Some(Activity::Waiting));

        std::fs::write(&path, format!("{bash}\n")).unwrap();
        assert_eq!(act(&path), Some(Activity::Busy));

        std::fs::write(&path, format!("{ask}\n{answer}\n")).unwrap();
        assert_eq!(act(&path), Some(Activity::Busy));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The VS Code case: the extension labels tool-invoking records `end_turn`
    /// (and splits a message into per-block records). We must read the `tool_use`
    /// block and stay Busy/Waiting, not trust `end_turn` and flip to Idle. A
    /// genuinely tool-less `end_turn` record is still Idle.
    #[test]
    fn tail_reads_end_turn_with_tool_use_by_block_not_stop_reason() {
        let dir = std::env::temp_dir().join(format!("cd-jsonl-vscode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");

        // end_turn stamped on a tool_use block → still Busy (work in progress).
        let tool = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"tool_use","name":"Bash","input":{}}]}}"#;
        std::fs::write(&path, format!("{tool}\n")).unwrap();
        assert_eq!(act(&path), Some(Activity::Busy));

        // end_turn stamped on a blocking tool → Waiting.
        let ask = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"tool_use","name":"AskUserQuestion","input":{}}]}}"#;
        std::fs::write(&path, format!("{ask}\n")).unwrap();
        assert_eq!(act(&path), Some(Activity::Waiting));

        // A tool-less end_turn record (pure text) is genuinely Idle.
        let text = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"done"}]}}"#;
        std::fs::write(&path, format!("{text}\n")).unwrap();
        assert_eq!(act(&path), Some(Activity::Idle));

        // A tool-less record mid-message (stop_reason tool_use) → Busy (more coming).
        let midtext = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"text","text":"let me check"}]}}"#;
        std::fs::write(&path, format!("{midtext}\n")).unwrap();
        assert_eq!(act(&path), Some(Activity::Busy));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// After `/compact` the transcript ends with a `compact_boundary` followed by
    /// re-injected summary + `user` + attachment records (no assistant). The
    /// session is awaiting input — Idle — not Busy (the bug a trailing `user`
    /// record would otherwise cause).
    #[test]
    fn tail_treats_post_compact_block_as_idle() {
        let dir = std::env::temp_dir().join(format!("cd-jsonl-compact-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let mut f = File::create(&path).unwrap();
        // Pre-compact turn, the boundary, then the post-compact summary/noise.
        writeln!(f, r#"{{"type":"assistant","message":{{"role":"assistant","stop_reason":"tool_use","content":[]}}}}"#).unwrap();
        writeln!(f, r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"manual"}}}}"#).unwrap();
        writeln!(f, r#"{{"type":"user","isCompactSummary":true,"message":{{"role":"user","content":"summary"}}}}"#).unwrap();
        writeln!(f, r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text"}}]}}}}"#).unwrap();
        writeln!(f, r#"{{"type":"attachment"}}"#).unwrap();
        writeln!(f, r#"{{"type":"queue-operation"}}"#).unwrap();
        writeln!(f, r#"{{"type":"file-history-snapshot"}}"#).unwrap();
        f.flush().unwrap();
        assert_eq!(act(&path), Some(Activity::Idle));

        // Once Claude starts answering post-compact, its assistant record is
        // newest → Busy again.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, r#"{{"type":"assistant","message":{{"role":"assistant","stop_reason":"tool_use","content":[]}}}}"#).unwrap();
        f.flush().unwrap();
        assert_eq!(act(&path), Some(Activity::Busy));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The launch→finish matching, on the real record shapes: a `tool_result`
    /// carrying `backgroundTaskId`, and a `<task-notification>` whose `<status>`
    /// is terminal. A `running` notification is interim output and must NOT clear
    /// the task; an unmatched launch stays outstanding.
    #[test]
    fn scan_background_matches_launch_to_terminal_status() {
        let launch = |id: &str| {
            format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","content":"Command running in background with ID: {id}."}}]}},"toolUseResult":{{"backgroundTaskId":"{id}"}}}}"#
            )
        };
        let notify = |id: &str, status: &str| {
            format!(
                r#"{{"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<task-id>{id}</task-id>\n<status>{status}</status>\n</task-notification>"}}"#
            )
        };

        // Launched, no notification yet → outstanding.
        let lines = [launch("bru9t4nm2")];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        assert!(scan_background(&refs).tasks);

        // A `running` (interim) notification does not finish it.
        let lines = [launch("bru9t4nm2"), notify("bru9t4nm2", "running")];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        assert!(scan_background(&refs).tasks);

        // Each terminal status clears its task.
        for status in ["completed", "failed", "killed", "stopped"] {
            let lines = [launch("bru9t4nm2"), notify("bru9t4nm2", status)];
            let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
            assert!(!scan_background(&refs).tasks, "{status} should finish the task");
        }

        // One of two launches still running → outstanding.
        let lines = [
            launch("aaa"),
            launch("bbb"),
            notify("aaa", "completed"),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        assert!(scan_background(&refs).tasks);

        // No background tasks at all.
        assert_eq!(scan_background(&["{\"type\":\"assistant\"}"]), BgScan::default());
    }

    /// Background agents, Monitors, `TaskStop` and scheduled wakeups, on the
    /// record shapes Claude Code writes (copied from real transcripts, trimmed).
    #[test]
    fn scan_background_reads_agents_monitors_and_wakeups() {
        let scan = |lines: &[&str]| scan_background(lines);
        let agent = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"Async agent launched"}]},"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a2804651cdc0cdaca","description":"Review t11"}}"#;
        let agent_done = r#"{"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<task-id>a2804651cdc0cdaca</task-id>\n<status>completed</status>\n<summary>Agent done</summary>\n</task-notification>"}"#;
        let monitor = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"armed"}]},"toolUseResult":{"taskId":"byfzus2f0","timeoutMs":1800000,"persistent":false}}"#;
        let monitor_event = r#"{"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<task-id>byfzus2f0</task-id>\n<summary>Monitor event: \"build\"</summary>\n<event>line 3</event>\n</task-notification>"}"#;
        let monitor_expired = r#"{"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<task-id>byfzus2f0</task-id>\n<summary>Monitor event: \"build\"</summary>\n<event>[Monitor expired after 30m with no events delivered.]</event>\n</task-notification>"}"#;
        let persistent = r#"{"type":"user","message":{"role":"user","content":[]},"toolUseResult":{"taskId":"bpers0001","timeoutMs":0,"persistent":true}}"#;
        let stop = r#"{"type":"user","message":{"role":"user","content":[]},"toolUseResult":{"message":"Successfully stopped task: byfzus2f0","task_id":"byfzus2f0","task_type":"monitor"}}"#;

        let monitor_at = |ts: &str| {
            format!(
                r#"{{"type":"user","timestamp":"{ts}","message":{{"role":"user","content":[]}},"toolUseResult":{{"taskId":"bmon00001","timeoutMs":60000,"persistent":false}}}}"#
            )
        };

        // A background agent runs until its notification arrives.
        assert!(scan(&[agent]).tasks);
        assert!(!scan(&[agent, agent_done]).tasks);

        // A Monitor ends on expiry or `TaskStop`, not on an ordinary event.
        assert!(scan(&[monitor, monitor_event]).tasks);
        assert!(!scan(&[monitor, monitor_expired]).tasks);
        assert!(!scan(&[monitor, stop]).tasks);

        // A Monitor with a timestamp ends at its time limit even with no record,
        // as when it is stopped from the tasks UI.
        let timed = monitor_at("2026-12-10T12:00:00.000Z");
        let s = scan(&[&timed]);
        let start = chrono::DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
            .unwrap()
            .timestamp_millis();
        assert!(!s.tasks);
        assert_eq!(s.monitor_until, Some(start + 60_000));
        assert!(s.outstanding(start + 59_999));
        assert!(!s.outstanding(start + 60_000));

        // A slow MCP call moved to the background runs until its notification.
        let mcp = r#"{"type":"user","message":{"role":"user","content":[]},"toolUseResult":[{"type":"text","text":"MCP tool \"blender/execute_blender_code\" is still running after 120s. It was moved to the background as task kbtwdh2sp and keeps running."}]}"#;
        let mcp_done = r#"{"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<task-id>kbtwdh2sp</task-id>\n<status>completed</status>\n</task-notification>"}"#;
        let quoted = r#"{"type":"user","message":{"role":"user","content":[]},"toolUseResult":[{"type":"text","text":"the log says it was moved to the background as task kbtwdh2sp"}]}"#;
        assert!(scan(&[mcp]).tasks);
        assert!(!scan(&[mcp, mcp_done]).tasks);
        assert!(!scan(&[quoted]).tasks);

        // A persistent Monitor never counts.
        assert!(!scan(&[persistent]).tasks);

        // The last wakeup result decides, and `stopped` cancels it.
        let wake = |at: i64, stopped: bool| {
            format!(
                r#"{{"type":"user","message":{{"role":"user","content":[]}},"toolUseResult":{{"scheduledFor":{at},"clampedDelaySeconds":1800,"wasClamped":false{}}}}}"#,
                if stopped { r#","stopped":true"# } else { "" }
            )
        };
        let (set, cancel) = (wake(5_000, false), wake(0, true));
        let s = scan(&[&set]);
        assert_eq!(s.wakeup_at, Some(5_000));
        assert!(s.outstanding(4_999));
        assert!(!s.outstanding(5_000), "a wakeup whose time has passed has fired");
        assert_eq!(scan(&[&set, &cancel]).wakeup_at, None);
    }

    /// End-to-end through `read_tail`: a finished turn (`end_turn` text) that left
    /// a background task running classifies Idle *and* reports bg outstanding —
    /// the pair the actor turns into `Background`. Once the task completes, bg
    /// clears and the turn reads as a plain finish.
    #[test]
    fn read_tail_pairs_idle_with_outstanding_background() {
        let dir = std::env::temp_dir().join(format!("cd-jsonl-bg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");

        let launch = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"running"}]},"toolUseResult":{"backgroundTaskId":"bz1"}}"#;
        let done_turn = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"kicked it off"}]}}"#;
        let finish = r#"{"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<task-id>bz1</task-id>\n<status>completed</status>\n</task-notification>"}"#;

        std::fs::write(&path, format!("{launch}\n{done_turn}\n")).unwrap();
        assert_eq!(read_tail(&path).map(|(a, b)| (a, b.tasks)), Some((Activity::Idle, true)));

        // Task finished: still an idle turn, but no longer outstanding.
        std::fs::write(&path, format!("{launch}\n{done_turn}\n{finish}\n")).unwrap();
        assert_eq!(read_tail(&path).map(|(a, b)| (a, b.tasks)), Some((Activity::Idle, false)));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
