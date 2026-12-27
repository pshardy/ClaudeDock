// Media strip backend: the images in each dock terminal's Claude session.
//
// One thread binds every dock terminal to the live session running in it. The
// binding comes from `SessionSnapshot::dock_terminal_id`, which the watcher
// resolves by walking the session's parent processes. For each bound session
// the thread tails the transcript with a `MediaReader`. It sends new images to
// the terminal window as `term-media` events, and keeps every terminal's list
// in `MediaState` so the window can seed itself with `term_media_list`.
//
// The thread polls once per second and reads a transcript only when its mtime
// changed. Hook events for prompts and tool calls nudge it, so an image usually
// appears within a few hundred milliseconds instead of waiting for the tick.

pub mod reader;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use crate::logging;
use crate::state::{read_registry, SessionRegistry};
use crate::term::TermManager;
use crate::watcher::jsonl_infer;
pub use reader::{MediaItem, MediaReader};

/// The poll interval when nothing has nudged the thread recently.
const IDLE_TICK: Duration = Duration::from_secs(1);
/// The poll interval for `FAST_WINDOW` after a nudge. A `PostToolUse` hook can
/// arrive before Claude Code appends the tool result, so a single read right
/// after the hook may miss it.
const FAST_TICK: Duration = Duration::from_millis(250);
const FAST_WINDOW: Duration = Duration::from_secs(2);
/// Minimum gap between project-folder scans for a session whose transcript is
/// not at the expected path.
const SCAN_RETRY: Duration = Duration::from_secs(30);
/// Cached session folders not modified for this long are deleted at startup.
const CACHE_MAX_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// A message to the media thread.
pub enum MediaMsg {
    /// A hook fired for `session_id`. `transcript_path` is the path the hook
    /// reported, which is more reliable than a path derived from the cwd.
    Nudge {
        session_id: String,
        transcript_path: Option<String>,
    },
}

/// Sender the hook layer uses to nudge the media thread. Managed state.
pub struct MediaTx(pub Mutex<Sender<MediaMsg>>);

impl MediaTx {
    pub fn nudge(&self, session_id: &str, transcript_path: Option<&str>) {
        let tx = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let _ = tx.send(MediaMsg::Nudge {
            session_id: session_id.to_string(),
            transcript_path: transcript_path.map(str::to_string),
        });
    }
}

/// The images of one terminal's current session.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermMedia {
    /// `None` until a Claude session has run in the terminal.
    pub session_id: Option<String>,
    pub items: Vec<MediaItem>,
}

/// Every terminal's images, keyed by terminal id. Managed state, written by the
/// media thread and read by `term_media_list`.
#[derive(Default)]
pub struct MediaState(pub Mutex<HashMap<String, TermMedia>>);

impl MediaState {
    pub fn get(&self, terminal_id: &str) -> TermMedia {
        let map = self.0.lock().unwrap_or_else(|p| p.into_inner());
        map.get(terminal_id).cloned().unwrap_or_default()
    }
}

/// Payload of the `term-media` event. `items` holds only new images, unless
/// `reset` is true. In that case the terminal switched to a new session, and
/// `items` is that session's complete list so far.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaEvent<'a> {
    pub terminal_id: &'a str,
    pub session_id: &'a str,
    pub items: &'a [MediaItem],
    pub reset: bool,
}

/// One terminal's binding to the session running in it.
struct Binding {
    session_id: String,
    cwd: String,
    reader: Option<MediaReader>,
    last_mtime: Option<i64>,
    last_scan: Option<Instant>,
}

/// Starts the media thread and registers `MediaState` and `MediaTx`. Call
/// after `TermManager` and the session registry are managed.
pub fn start<R: Runtime>(app: AppHandle<R>, registry: SessionRegistry) {
    let (tx, rx) = mpsc::channel();
    app.manage(MediaState::default());
    app.manage(MediaTx(Mutex::new(tx)));

    let cache_root = match app.path().app_cache_dir() {
        Ok(dir) => dir.join("media"),
        Err(e) => {
            logging::log(&format!("media: no cache dir, media strip disabled: {e}"));
            return;
        }
    };
    let Some(projects_dir) = crate::paths::claude_dir(&app).map(|d| d.join("projects")) else {
        logging::log("media: no Claude config dir, media strip disabled");
        return;
    };

    std::thread::Builder::new()
        .name("media".into())
        .spawn(move || {
            prune_cache(&cache_root);
            run(app, registry, rx, cache_root, projects_dir);
        })
        .expect("spawn media thread");
}

fn run<R: Runtime>(
    app: AppHandle<R>,
    registry: SessionRegistry,
    rx: Receiver<MediaMsg>,
    cache_root: PathBuf,
    projects_dir: PathBuf,
) {
    let mut bindings: HashMap<String, Binding> = HashMap::new();
    // Transcript paths reported by hooks, keyed by session id.
    let mut hinted: HashMap<String, PathBuf> = HashMap::new();
    let mut fast_until = Instant::now();

    loop {
        let timeout = if Instant::now() < fast_until { FAST_TICK } else { IDLE_TICK };
        match rx.recv_timeout(timeout) {
            Ok(MediaMsg::Nudge { session_id, transcript_path }) => {
                if let Some(p) = transcript_path {
                    hinted.insert(session_id, PathBuf::from(p));
                }
                fast_until = Instant::now() + FAST_WINDOW;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        tick(&app, &registry, &mut bindings, &hinted, &cache_root, &projects_dir);
    }
}

fn tick<R: Runtime>(
    app: &AppHandle<R>,
    registry: &SessionRegistry,
    bindings: &mut HashMap<String, Binding>,
    hinted: &HashMap<String, PathBuf>,
    cache_root: &std::path::Path,
    projects_dir: &std::path::Path,
) {
    let Some(mgr) = app.try_state::<TermManager>() else { return };
    let Some(state) = app.try_state::<MediaState>() else { return };
    let terminal_ids: Vec<String> = mgr.payload().terminals.into_iter().map(|t| t.id).collect();

    // Forget terminals that were closed.
    bindings.retain(|id, _| terminal_ids.contains(id));
    state
        .0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|id, _| terminal_ids.contains(id));

    // The live session in each terminal. Several snapshots can name the same
    // terminal, for example a session that ended and the one that replaced it,
    // so the newest live one wins.
    let live: HashMap<String, (String, String)> = {
        let sessions = read_registry(registry);
        let mut best: HashMap<String, (i64, String, String)> = HashMap::new();
        for s in sessions.iter().filter(|s| s.ended_at.is_none()) {
            let Some(term) = &s.dock_terminal_id else { continue };
            let started = s.started_at.unwrap_or(0);
            if best.get(term).is_none_or(|(t, _, _)| started > *t) {
                best.insert(term.clone(), (started, s.session_id.clone(), s.cwd.clone()));
            }
        }
        best.into_iter().map(|(k, (_, id, cwd))| (k, (id, cwd))).collect()
    };

    for terminal_id in &terminal_ids {
        // Rebind when a different session now runs in the terminal. A terminal
        // whose session ended keeps its binding, so the strip keeps its images.
        if let Some((session_id, cwd)) = live.get(terminal_id) {
            let changed = bindings.get(terminal_id).is_none_or(|b| &b.session_id != session_id);
            if changed {
                bindings.insert(
                    terminal_id.clone(),
                    Binding {
                        session_id: session_id.clone(),
                        cwd: cwd.clone(),
                        reader: None,
                        last_mtime: None,
                        last_scan: None,
                    },
                );
                set_items(app, &state, terminal_id, session_id, Vec::new(), true);
            }
        }
        let Some(binding) = bindings.get_mut(terminal_id) else { continue };
        let new_items = poll_binding(binding, hinted, cache_root, projects_dir);
        // A video or a named image file is served from its original location,
        // outside the cache folder the asset protocol allows by default. Allow
        // each one file.
        for item in &new_items {
            if matches!(
                item.source,
                reader::MediaSource::Video { .. } | reader::MediaSource::File { .. }
            ) {
                if let Err(e) = app.asset_protocol_scope().allow_file(&item.path) {
                    logging::log(&format!("media: scope refused {}: {e}", item.path));
                }
            }
        }
        if !new_items.is_empty() {
            let session_id = binding.session_id.clone();
            set_items(app, &state, terminal_id, &session_id, new_items, false);
        }
    }
}

/// Reads the binding's transcript if it changed, and returns the new images.
fn poll_binding(
    binding: &mut Binding,
    hinted: &HashMap<String, PathBuf>,
    cache_root: &std::path::Path,
    projects_dir: &std::path::Path,
) -> Vec<MediaItem> {
    // A hook's path replaces a derived one.
    let hint = hinted.get(&binding.session_id).filter(|p| p.is_file());
    let needs_reader = match (&binding.reader, hint) {
        (None, _) => true,
        (Some(r), Some(h)) => r.path() != h.as_path(),
        (Some(_), None) => false,
    };
    if needs_reader {
        let path = match hint {
            Some(h) => Some(h.clone()),
            None => {
                let scan_due = binding.last_scan.is_none_or(|t| t.elapsed() >= SCAN_RETRY);
                if scan_due {
                    binding.last_scan = Some(Instant::now());
                }
                jsonl_infer::locate_transcript(projects_dir, &binding.session_id, &binding.cwd, scan_due)
            }
        };
        let Some(path) = path else { return Vec::new() };
        binding.reader = Some(MediaReader::new(
            path,
            binding.session_id.clone(),
            cache_root.join(&binding.session_id),
        ));
        binding.last_mtime = None;
    }
    let Some(reader) = binding.reader.as_mut() else { return Vec::new() };
    let mtime = jsonl_infer::mtime_ms(reader.path());
    if mtime.is_none() || mtime == binding.last_mtime {
        return Vec::new();
    }
    binding.last_mtime = mtime;
    match reader.poll() {
        Ok(items) => items,
        Err(e) => {
            logging::log(&format!("media: read {} failed: {e}", reader.path().display()));
            Vec::new()
        }
    }
}

/// Stores the terminal's new images and emits `term-media`. With `reset`, the
/// list is replaced. Otherwise the items are appended, skipping ids already
/// present (a replaced transcript is read again from the start).
fn set_items<R: Runtime>(
    app: &AppHandle<R>,
    state: &MediaState,
    terminal_id: &str,
    session_id: &str,
    items: Vec<MediaItem>,
    reset: bool,
) {
    let added: Vec<MediaItem> = {
        let mut map = state.0.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.entry(terminal_id.to_string()).or_default();
        if reset {
            entry.session_id = Some(session_id.to_string());
            entry.items = items.clone();
            items
        } else {
            let added: Vec<MediaItem> = items
                .into_iter()
                .filter(|i| !entry.items.iter().any(|e| e.id == i.id))
                .collect();
            entry.items.extend(added.iter().cloned());
            added
        }
    };
    if added.is_empty() && !reset {
        return;
    }
    let event = MediaEvent { terminal_id, session_id, items: &added, reset };
    if let Err(e) = app.emit_to("terminal", "term-media", event) {
        logging::log(&format!("media: emit failed: {e}"));
    }
    crate::remote::server::media_changed(app, terminal_id, session_id, &added, reset);
}

/// Deletes cached session folders not modified for `CACHE_MAX_AGE`.
fn prune_cache(cache_root: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(cache_root) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > CACHE_MAX_AGE);
        if old && entry.path().is_dir() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}
