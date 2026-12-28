// Connects to the docks on other PCs and shows their terminals here. See the
// parent module for the whole picture.
//
// Each PC of the setting `remotePcs` has a `Link` with a thread that starts the
// PC's command, talks to it over its standard input and output, and starts it
// again after a pause when it ends. The threads block on the command's pipes,
// so they are plain threads.
//
// While a connection is down, the PC's last known terminals stay listed, and
// the ones the user has open here stay attached in `viewers`. After the next
// connection they are attached again, and the replay brings them up to date.
// Typing fails in between, so no keystroke is kept and sent later. The last
// known sessions stay listed too. The windows show both as not reachable.
//
// `apply` adds, changes and removes links while the dock runs. A removed link's
// thread ends by itself, and `stopped` tells it to.

use super::proto::{
    self, Action, Opened, Outcome, Preamble, RemoteSession, RemoteTerm, Report, Request, DEAD_AFTER, MAX_INPUT,
    PING_EVERY, PROTOCOL,
};
use super::{view_key, RemotePc};
use crate::jobs::Job;
use crate::logging;
use crate::media::{MediaEvent, MediaItem, TermMedia};
use crate::ptyhost::proto::{self as frames, Frame};
use crate::term::size::Grid;
use crate::term::TermManager;
use crate::watcher::Activity;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Pauses between attempts to connect. The last one repeats.
const RETRY_AFTER: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
];

/// How long the user waits for the answer to an `Action`. Opening a terminal can
/// start the PTY host there, which takes a few seconds.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);

/// How often the dock checks which remote terminal the user is looking at.
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// The most of the command's error output that is kept.
const MAX_ERROR: usize = 300;

/// How many frames wait for the command to take them. Typing fails when the
/// queue is full. A paste is sent in frames of `MAX_INPUT` bytes.
const OUTGOING: usize = 1024;

/// How many notifications wait for the list that has their session.
const MAX_EARLY: usize = 50;

/// How many notifications one PC can show in a minute.
const MAX_NOTIFIED: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Connecting,
    Connected,
    Unreachable,
}

/// One PC as the windows see it. Sent as `remote-update` and by `remote_list`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PcView {
    pub id: String,
    pub name: String,
    /// The color that the user chose, if any.
    pub color: Option<String>,
    pub status: Status,
    /// Why the last attempt failed, in the command's own words.
    pub error: Option<String>,
    /// When the PC last sent anything, in epoch ms. `None` before the first
    /// connection. Kept up to date only while the PC is not connected.
    pub last_contact: Option<i64>,
    pub terminals: Vec<TermView>,
    pub sessions: Vec<SessionView>,
    /// Whether `sessions` was received since the dock started. Without it, the
    /// PC may have sessions that are not listed.
    pub sessions_known: bool,
    /// Without the failures that the user cleared here.
    pub jobs: Vec<Job>,
    /// Whether a tool there has a job file, also while it has no jobs. For an
    /// older dock, which doesn't say, whether it has sent a job since this dock
    /// started.
    pub has_job_tool: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TermView {
    /// What `term_select` takes to show this terminal.
    pub key: String,
    #[serde(flatten)]
    pub term: RemoteTerm,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionView {
    /// Names the session in the windows here, in the form of a view key.
    pub key: String,
    /// The view key of the terminal it runs in.
    pub terminal_key: Option<String>,
    #[serde(flatten)]
    pub session: RemoteSession,
}

/// What a menu or a notification needs to know about a session.
pub struct SessionRef {
    pub key: String,
    pub pc: String,
    pub pc_name: String,
    pub id: String,
    /// The view key of its terminal.
    pub terminal: Option<String>,
    pub host: String,
    pub ended: bool,
    pub muted: bool,
    pub has_custom_name: bool,
}

/// A terminal of the other PC that is open here.
struct View {
    channel: Channel<InvokeResponseBody>,
    grid: Grid,
}

struct State {
    status: Status,
    error: Option<String>,
    last_contact: Option<i64>,
    /// The name that the other dock reports.
    reported_name: Option<String>,
    /// What the other dock supports, from its `Hello`.
    features: Vec<String>,
    terminals: Vec<RemoteTerm>,
    sessions: Vec<RemoteSession>,
    sessions_known: bool,
    jobs: Vec<Job>,
    has_job_tool: bool,
    /// The images of each terminal that is open here.
    media: HashMap<String, TermMedia>,
    viewers: HashMap<String, View>,
    /// Frames for the other dock, while connected.
    out: Option<mpsc::SyncSender<Vec<u8>>>,
    /// Who waits for the answer to an `Action`, by its number.
    asked: HashMap<u64, mpsc::Sender<Outcome>>,
    /// What the other dock was told last in `Request::Looking`.
    looking: (Option<String>, Option<String>),
    /// Notifications about sessions that the list here lacked, because the
    /// newest list was still on its way. They count once it has arrived.
    early: Vec<(String, bool)>,
    /// The notifications of the last minute: session, needs-you, time.
    notified: Vec<(String, bool, Instant)>,
    /// The running command.
    child: Option<Arc<Mutex<Child>>>,
}

struct Link {
    id: String,
    command: Vec<String>,
    /// The name and the color from the settings, which can change while the
    /// connection stays.
    label: Mutex<(String, Option<String>)>,
    /// The PC was removed from the settings.
    stopped: AtomicBool,
    state: Mutex<State>,
    /// Held while an image is sent there. The dock there puts the parts of one
    /// image together at a time.
    upload: Mutex<()>,
    /// Ends the pause before the next attempt.
    retry: (Mutex<bool>, Condvar),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Why another dock did not do what it was asked. The text of each one is for
/// the user.
#[derive(Debug)]
pub enum AskError {
    NotSetUp,
    /// Nothing was sent.
    Unreachable,
    /// The dock there is too old for this request. Nothing was sent.
    Unsupported(String),
    /// It was sent, but no answer came, so it may have been done.
    NoAnswer(String),
    /// The other dock answered with an error.
    Refused(String),
}

impl std::fmt::Display for AskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AskError::NotSetUp => f.write_str(NOT_SET_UP),
            AskError::Unreachable => f.write_str(&not_reachable()),
            AskError::Unsupported(e) | AskError::NoAnswer(e) | AskError::Refused(e) => f.write_str(e),
        }
    }
}

const NOT_SET_UP: &str = "That PC isn't set up.";

fn not_reachable() -> String {
    "That PC isn't reachable right now.".to_string()
}

/// Managed state: the connections to all configured PCs, in the order of the
/// settings.
#[derive(Default)]
pub struct RemoteManager {
    links: Mutex<Vec<Arc<Link>>>,
    /// Whether the thread runs that reports what the user looks at.
    watches_looks: AtomicBool,
}

/// The activities of all sessions on connected PCs, for the tray icon. With
/// `hide_sdk`, the ones that the panel hides are left out.
pub fn activities<R: Runtime>(app: &AppHandle<R>, hide_sdk: bool) -> Vec<Activity> {
    let Some(mgr) = app.try_state::<RemoteManager>() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for link in mgr.links() {
        let st = lock(&link.state);
        if st.status == Status::Connected {
            out.extend(st.sessions.iter().filter(|s| s.ended_at.is_none() && !(hide_sdk && s.host == "SDK")).map(
                |s| match s.activity.as_str() {
                    "waiting" => Activity::Waiting,
                    "busy" | "background" => Activity::Busy,
                    _ => Activity::Idle,
                },
            ));
        }
    }
    out
}

impl RemoteManager {
    /// Makes the connections fit the settings. A PC whose command did not
    /// change keeps its connection.
    pub fn apply<R: Runtime>(&self, app: &AppHandle<R>, pcs: Vec<RemotePc>) {
        let mut removed = Vec::new();
        {
            let mut links = lock(&self.links);
            let mut old = std::mem::take(&mut *links);
            for pc in pcs {
                if !pc.is_valid() || links.iter().any(|l| l.id == pc.id) {
                    logging::log("REMOTE ignored an entry of remotePcs: its id or command is unusable");
                    continue;
                }
                let label = (pc.name, pc.color);
                if let Some(at) = old.iter().position(|l| l.id == pc.id && l.command == pc.command) {
                    let link = old.remove(at);
                    *lock(&link.label) = label;
                    links.push(link);
                } else {
                    let link = Arc::new(Link::new(pc.id, pc.command, label));
                    links.push(link.clone());
                    let app = app.clone();
                    std::thread::spawn(move || link.run(&app));
                }
            }
            if !links.is_empty() && !self.watches_looks.swap(true, Ordering::Relaxed) {
                let app = app.clone();
                std::thread::spawn(move || report_looks(&app));
            }
            removed.append(&mut old);
        }
        for link in removed {
            // Ending the command can take a moment, and this may be the main
            // thread.
            let app = app.clone();
            std::thread::spawn(move || link.stop(&app));
        }
        let _ = app.emit("remote-update", self.list());
    }

    fn links(&self) -> Vec<Arc<Link>> {
        lock(&self.links).clone()
    }

    pub fn list(&self) -> Vec<PcView> {
        self.links().iter().map(|l| l.view()).collect()
    }

    fn link(&self, pc: &str) -> Result<Arc<Link>, String> {
        self.links().into_iter().find(|l| l.id == pc).ok_or_else(|| NOT_SET_UP.to_string())
    }

    /// The images of a terminal that is open here.
    pub fn media(&self, pc: &str, terminal: &str) -> Option<TermMedia> {
        lock(&self.link(pc).ok()?.state).media.get(terminal).cloned()
    }

    /// The jobs of a PC, as in `PcView::jobs`.
    pub fn jobs(&self, pc: &str) -> Vec<Job> {
        self.link(pc).map(|l| lock(&l.state).jobs.clone()).unwrap_or_default()
    }

    /// The user cleared failures of `pc`, so they leave the list.
    pub fn jobs_cleared<R: Runtime>(&self, app: &AppHandle<R>, pc: &str) {
        if let Ok(link) = self.link(pc) {
            crate::jobs::hide_cleared(app, pc, &mut lock(&link.state).jobs);
            link.emit(app);
        }
    }

    /// The session that `key` names, as in `SessionView::key`.
    pub fn session(&self, key: &str) -> Option<SessionRef> {
        self.links().iter().find_map(|l| l.session(|id| view_key(&l.id, id) == key))
    }

    /// Sends a PNG to a PC and returns the path of the file there. Each part waits
    /// for the answer to the one before, so typing and output go on between them.
    pub fn send_image(&self, pc: &str, png: &[u8]) -> Result<String, String> {
        let link = self.link(pc)?;
        let _uploading = lock(&link.upload);
        let mut path = None;
        for (i, (part, last)) in super::image::parts(png)?.into_iter().enumerate() {
            path = self.ask(pc, Action::Image { first: i == 0, part, last }).map_err(|e| e.to_string())?.path;
        }
        path.ok_or_else(|| "The dock there didn't save the image.".to_string())
    }

    /// Asks the other dock to do something and waits for its answer. Call it
    /// from a thread that may block.
    pub fn ask(&self, pc: &str, action: Action) -> Result<Outcome, AskError> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let link = self.link(pc).map_err(|_| AskError::NotSetUp)?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let (tx, answer) = mpsc::channel();
        {
            let mut st = lock(&link.state);
            let lacks = action.needs().is_some_and(|need| !st.features.iter().any(|f| f == need));
            if st.out.is_some() && lacks {
                return Err(AskError::Unsupported("Claude Dock on that PC is too old for this. Update it.".to_string()));
            }
            st.send(&Request::Do { n, action }).map_err(|_| AskError::Unreachable)?;
            st.asked.insert(n, tx);
        }
        let outcome = answer.recv_timeout(ANSWER_WITHIN);
        lock(&link.state).asked.remove(&n);
        match outcome {
            Ok(Outcome { error: Some(e), .. }) => Err(AskError::Refused(e)),
            Ok(outcome) => Ok(outcome),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(AskError::NoAnswer(format!("{} didn't answer.", link.name())))
            }
            // It may have been done, so this doesn't say that it failed.
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(AskError::NoAnswer(format!("The connection to {} ended before it answered.", link.name())))
            }
        }
    }

    /// Shows a terminal here that was just opened on `pc`. Waits for the list
    /// that has it, because the answer to `Open` can come first. Call it from a
    /// thread that may block.
    pub fn show_new<R: Runtime>(&self, app: &AppHandle<R>, pc: &str, id: &str) -> Result<(), String> {
        let key = view_key(pc, id);
        let until = Instant::now() + Duration::from_secs(5);
        while !self.contains(&key) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        app.state::<crate::term::TermManager>().select(app, Some(key))
    }

    /// Whether `key` names a terminal that another PC lists.
    pub fn contains(&self, key: &str) -> bool {
        self.links().iter().any(|l| lock(&l.state).terminals.iter().any(|t| view_key(&l.id, &t.id) == key))
    }

    /// Shows a terminal here: its output so far, then live output. The viewer
    /// decides the terminal's size, because the user has just opened it.
    pub fn attach(&self, pc: &str, id: &str, grid: Grid, channel: Channel<InvokeResponseBody>) -> Result<(), String> {
        let link = self.link(pc)?;
        let mut st = lock(&link.state);
        st.viewers.insert(id.to_string(), View { channel, grid });
        // Without a connection, the terminal is attached once there is one.
        let _ = st.send_attach(id, Opened::ByUser);
        Ok(())
    }

    pub fn detach(&self, pc: &str, id: &str) -> Result<(), String> {
        let link = self.link(pc)?;
        let mut st = lock(&link.state);
        st.media.remove(id);
        if st.viewers.remove(id).is_some() {
            let _ = st.send(&Request::Detach { id: id.to_string() });
        }
        Ok(())
    }

    pub fn write(&self, pc: &str, id: &str, data: &str) -> Result<(), String> {
        let link = self.link(pc)?;
        let st = lock(&link.state);
        for part in data.as_bytes().chunks(MAX_INPUT) {
            st.send_bytes(frames::encode(&Frame::Input { id: id.to_string(), data: part.to_vec() }))?;
        }
        Ok(())
    }

    pub fn resize(&self, pc: &str, id: &str, grid: Grid) -> Result<(), String> {
        let link = self.link(pc)?;
        let mut st = lock(&link.state);
        if let Some(v) = st.viewers.get_mut(id) {
            v.grid = grid;
        }
        // A size that can't be sent now goes with the next attach.
        let _ = st.send(&Request::Resize { id: id.to_string(), rows: grid.0, cols: grid.1 });
        Ok(())
    }

    /// The user works with this terminal here, so this dock decides its size.
    pub fn mark_used(&self, pc: &str, id: &str) -> Result<(), String> {
        let link = self.link(pc)?;
        let st = lock(&link.state);
        st.send(&Request::Used { id: id.to_string() })
    }

    /// Tries to connect now instead of after the pause.
    pub fn reconnect(&self, pc: &str) -> Result<(), String> {
        self.link(pc)?.wake();
        Ok(())
    }
}

impl State {
    fn send_bytes(&self, bytes: Vec<u8>) -> Result<(), String> {
        self.out.as_ref().and_then(|tx| tx.try_send(bytes).ok()).ok_or_else(not_reachable)
    }

    fn send(&self, request: &Request) -> Result<(), String> {
        self.send_bytes(proto::encode(request))
    }

    /// Attaches a terminal that is open here.
    fn send_attach(&self, id: &str, reason: Opened) -> Result<(), String> {
        let Some(v) = self.viewers.get(id) else {
            return Ok(());
        };
        self.send(&Request::Attach { id: id.to_string(), rows: v.grid.0, cols: v.grid.1, reason })
    }
}

/// How a connection ended.
struct Ended {
    /// Whether the other dock had answered.
    was_connected: bool,
    reason: String,
}

/// Tells each PC which of its terminals the user is looking at here, so that it
/// treats the session as seen. Runs as long as the dock.
fn report_looks<R: Runtime>(app: &AppHandle<R>) {
    loop {
        std::thread::sleep(LOOK_EVERY);
        let (Some(mgr), Some(terms)) = (app.try_state::<RemoteManager>(), app.try_state::<TermManager>()) else {
            continue;
        };
        let links = mgr.links();
        if links.is_empty() {
            continue;
        }
        let on_screen = terms.view_on_screen(app);
        for link in links {
            let mut st = lock(&link.state);
            let shown = on_screen.as_ref().and_then(|(key, attended)| {
                let term = st.terminals.iter().find(|t| view_key(&link.id, &t.id) == *key)?;
                Some((term.id.clone(), *attended))
            });
            let looked_at = shown.as_ref().filter(|(_, attended)| *attended).map(|(id, _)| id.clone());
            let now = (looked_at, shown.map(|(id, _)| id));
            let report = Request::Looking { looked_at: now.0.clone(), shown: now.1.clone() };
            if st.looking != now && st.send(&report).is_ok() {
                st.looking = now;
            }
        }
    }
}

impl Link {
    fn new(id: String, command: Vec<String>, label: (String, Option<String>)) -> Self {
        Link {
            id,
            command,
            label: Mutex::new(label),
            stopped: AtomicBool::new(false),
            upload: Mutex::new(()),
            state: Mutex::new(State {
                status: Status::Connecting,
                error: None,
                last_contact: None,
                reported_name: None,
                features: Vec::new(),
                terminals: Vec::new(),
                sessions: Vec::new(),
                sessions_known: false,
                jobs: Vec::new(),
                has_job_tool: false,
                media: HashMap::new(),
                viewers: HashMap::new(),
                out: None,
                asked: HashMap::new(),
                looking: (None, None),
                early: Vec::new(),
                notified: Vec::new(),
                child: None,
            }),
            retry: Default::default(),
        }
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Ends the connection for good. Its terminals keep running there.
    fn stop<R: Runtime>(&self, app: &AppHandle<R>) {
        self.stopped.store(true, Ordering::SeqCst);
        let (child, terminals) = {
            let mut st = lock(&self.state);
            st.out = None;
            st.viewers.clear();
            st.sessions.clear();
            (st.child.take(), std::mem::take(&mut st.terminals))
        };
        if let Some(child) = child {
            end(&mut lock(&child));
        }
        self.wake();
        if let Some(mgr) = app.try_state::<TermManager>() {
            for t in terminals {
                mgr.forget_view(app, &view_key(&self.id, &t.id));
            }
        }
        logging::log(&format!("REMOTE pc={} removed", self.id));
    }

    /// Ends the pause before the next attempt.
    fn wake(&self) {
        *lock(&self.retry.0) = true;
        self.retry.1.notify_all();
    }

    fn name(&self) -> String {
        self.name_with(&lock(&self.state))
    }

    fn name_with(&self, st: &State) -> String {
        Some(lock(&self.label).0.trim().to_string())
            .filter(|n| !n.is_empty())
            .or_else(|| st.reported_name.clone())
            .unwrap_or_else(|| self.id.clone())
    }

    /// The first session whose id fits `test`.
    fn session(&self, test: impl Fn(&str) -> bool) -> Option<SessionRef> {
        let st = lock(&self.state);
        let s = st.sessions.iter().find(|s| test(&s.id))?;
        Some(SessionRef {
            key: view_key(&self.id, &s.id),
            pc: self.id.clone(),
            pc_name: self.name_with(&st),
            id: s.id.clone(),
            terminal: s.terminal.as_ref().map(|t| view_key(&self.id, t)),
            host: s.host.clone(),
            ended: s.ended_at.is_some(),
            muted: s.muted,
            has_custom_name: s.custom_name.as_deref().is_some_and(|n| !n.trim().is_empty()),
        })
    }

    fn view(&self) -> PcView {
        let st = lock(&self.state);
        PcView {
            id: self.id.clone(),
            name: self.name_with(&st),
            color: lock(&self.label).1.clone(),
            sessions_known: st.sessions_known,
            jobs: st.jobs.clone(),
            has_job_tool: st.has_job_tool,
            status: st.status,
            error: st.error.clone(),
            last_contact: st.last_contact,
            terminals: st
                .terminals
                .iter()
                .map(|t| TermView { key: view_key(&self.id, &t.id), term: t.clone() })
                .collect(),
            sessions: st
                .sessions
                .iter()
                .map(|s| SessionView {
                    key: view_key(&self.id, &s.id),
                    terminal_key: s.terminal.as_ref().map(|t| view_key(&self.id, t)),
                    session: s.clone(),
                })
                .collect(),
        }
    }

    /// Sends a `Ping` from time to time, and ends the command when nothing has
    /// arrived for `DEAD_AFTER`. The reader then sees the end of the stream.
    /// Runs until the returned value is dropped.
    fn watch(
        self: &Arc<Self>,
        child: Arc<Mutex<Child>>,
        heard: Arc<Mutex<Instant>>,
        out: mpsc::SyncSender<Vec<u8>>,
    ) -> mpsc::Sender<()> {
        let (over, ended) = mpsc::channel();
        let link = self.clone();
        std::thread::spawn(move || loop {
            match ended.recv_timeout(PING_EVERY) {
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                _ => return,
            }
            if lock(&heard).elapsed() > DEAD_AFTER {
                // Typing fails from here on, whatever the command still does.
                lock(&link.state).out = None;
                end(&mut lock(&child));
                return;
            }
            // A full queue means that the other dock doesn't read. This thread
            // must not wait for it.
            let _ = out.try_send(proto::encode(&Request::Ping));
        });
        over
    }

    fn emit<R: Runtime>(&self, app: &AppHandle<R>) {
        if let Some(mgr) = app.try_state::<RemoteManager>() {
            let _ = app.emit("remote-update", mgr.list());
        }
    }

    fn run<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) {
        let mut failures = 0;
        while !self.is_stopped() {
            let ended = self.connect(app);
            if self.is_stopped() {
                return;
            }
            {
                let mut st = lock(&self.state);
                st.out = None;
                st.child = None;
                // Whoever still waits for an answer gets an error now.
                st.asked.clear();
                st.status = Status::Unreachable;
                st.error = Some(ended.reason);
            }
            // The reason can hold text from the other PC, so it is shown, but
            // only the fact is logged.
            if ended.was_connected || failures == 0 {
                logging::log(&format!("REMOTE pc={} not reachable, trying again", self.id));
            }
            self.emit(app);
            failures = if ended.was_connected { 0 } else { failures + 1 };
            let pause = RETRY_AFTER[failures.min(RETRY_AFTER.len() - 1)];
            let (flag, wake) = &self.retry;
            let (mut now, _) = wake
                .wait_timeout_while(lock(flag), pause, |now| !*now)
                .unwrap_or_else(|p| p.into_inner());
            *now = false;
        }
    }

    /// Runs one connection from start to end.
    fn connect<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) -> Ended {
        let failed = |reason: String| Ended { was_connected: false, reason };
        let mut child = match start(&self.command) {
            Ok(c) => c,
            Err(e) => return failed(format!("Couldn't start {}: {e}", self.command[0])),
        };
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return failed("The command has no standard streams.".to_string());
        };
        let (said_tx, said) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = said_tx.send(first_error(stderr));
        });
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(OUTGOING);
        std::thread::spawn(move || write_all(stdin, &rx));
        let heard = Arc::new(Mutex::new(Instant::now()));
        let child = Arc::new(Mutex::new(child));
        lock(&self.state).child = Some(child.clone());
        if self.is_stopped() {
            // `stop` may have come before it could see this command.
            end(&mut lock(&child));
        }
        let over = self.watch(child.clone(), heard.clone(), tx.clone());

        let _ = tx.send(proto::encode(&Request::Hello { protocol: PROTOCOL, features: proto::features() }));
        let mut was_connected = false;
        let result = self.read(app, stdout, &heard, tx, &mut was_connected);

        // Dropping `over` ends the watch thread. The command may still run if
        // the connection ended for a reason on this side.
        drop(over);
        lock(&self.state).out = None;
        {
            let mut child = lock(&child);
            end(&mut child);
            let _ = child.wait();
        }
        // A process that the command started may keep standard error open.
        let said = said.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
        let reason = match result {
            Err(reason) => reason,
            Ok(()) if !said.is_empty() => said,
            Ok(()) => "The connection ended.".to_string(),
        };
        Ended { was_connected, reason }
    }

    /// Reads until the stream ends. `Err` carries a reason found on this side.
    fn read<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        mut from: ChildStdout,
        heard: &Mutex<Instant>,
        out: mpsc::SyncSender<Vec<u8>>,
        was_connected: &mut bool,
    ) -> Result<(), String> {
        let mut preamble = Preamble::default();
        let mut byte = [0u8; 1];
        loop {
            if from.read_exact(&mut byte).is_err() {
                return Ok(());
            }
            if preamble.push(byte[0]) {
                break;
            }
            if preamble.too_long() {
                return Err("The command's output isn't from Claude Dock.".to_string());
            }
        }
        while let Ok(frame) = read_frame(&mut from, heard) {
            if !*was_connected {
                let Frame::Json(body) = &frame else {
                    return Err("The other dock didn't greet first.".to_string());
                };
                let Ok(Report::Hello { protocol, name, features }) = serde_json::from_slice(body) else {
                    return Err("The other dock didn't greet first.".to_string());
                };
                if protocol != PROTOCOL {
                    return Err(format!(
                        "The dock there speaks version {protocol} and this one version {PROTOCOL}. Update the older one."
                    ));
                }
                *was_connected = true;
                self.connected(proto::clean_name(&name), features, out.clone());
                self.emit(app);
                continue;
            }
            lock(&self.state).last_contact = Some(chrono::Utc::now().timestamp_millis());
            match frame {
                Frame::Output { id, data } => {
                    self.show(&id, InvokeResponseBody::Raw(data));
                }
                Frame::Json(body) => match serde_json::from_slice(&body) {
                    Ok(Report::Terminals { mut terminals }) => {
                        terminals.truncate(proto::MAX_TERMINALS);
                        terminals.retain_mut(|t| t.accept());
                        self.set_terminals(app, terminals);
                    }
                    // The window clears the terminal when it gets text instead
                    // of bytes.
                    Ok(Report::Replay { id }) => {
                        self.show(&id, InvokeResponseBody::Json("\"clear\"".to_string()));
                    }
                    Ok(Report::Sessions { now, mut sessions }) => {
                        let offset = chrono::Utc::now().timestamp_millis() - now;
                        sessions.truncate(proto::MAX_SESSIONS);
                        sessions.retain_mut(|s| s.accept());
                        for s in &mut sessions {
                            s.shift_times(offset);
                        }
                        let early = {
                            let mut st = lock(&self.state);
                            st.sessions = sessions;
                            st.sessions_known = true;
                            std::mem::take(&mut st.early)
                        };
                        self.emit(app);
                        for (session, needs_you) in early {
                            self.notify(app, &session, needs_you);
                        }
                    }
                    Ok(Report::Media { terminal, session_id, items, reset }) => {
                        self.add_media(app, &terminal, &session_id, items, reset);
                    }
                    Ok(Report::Jobs { now, mut jobs, has_tool }) => {
                        let offset = chrono::Utc::now().timestamp_millis() - now;
                        jobs.truncate(proto::MAX_JOBS);
                        jobs.retain_mut(|j| j.accept());
                        jobs.iter_mut().for_each(|j| j.shift_times(offset));
                        {
                            // Both under the lock, so that a job that the user
                            // clears right now can't come back.
                            let mut st = lock(&self.state);
                            st.has_job_tool = has_tool.unwrap_or(st.has_job_tool || !jobs.is_empty());
                            crate::jobs::hide_cleared(app, &self.id, &mut jobs);
                            st.jobs = jobs;
                        }
                        self.emit(app);
                    }
                    Ok(Report::Did { n, mut outcome }) => {
                        outcome.accept();
                        if let Some(waiting) = lock(&self.state).asked.remove(&n) {
                            let _ = waiting.send(outcome);
                        }
                    }
                    Ok(Report::Attention { session, needs_you }) => {
                        if proto::is_id(&session) && !self.notify(app, &session, needs_you) {
                            let mut st = lock(&self.state);
                            if st.early.len() < MAX_EARLY {
                                st.early.push((session, needs_you));
                            }
                        }
                    }
                    Ok(Report::Hello { .. } | Report::Ping) | Err(_) => {}
                },
                Frame::Input { .. } => {}
            }
        }
        Ok(())
    }

    /// Notes new images of a terminal and tells the window that shows it.
    fn add_media<R: Runtime>(&self, app: &AppHandle<R>, terminal: &str, session: &str, items: Vec<MediaItem>, reset: bool) {
        let items = super::media::accept(&self.id, terminal, items);
        {
            let mut st = lock(&self.state);
            if !st.viewers.contains_key(terminal) || !proto::is_id(session) {
                return;
            }
            let known = st.media.entry(terminal.to_string()).or_default();
            if reset || known.session_id.as_deref() != Some(session) {
                *known = TermMedia { session_id: Some(session.to_string()), items: Vec::new() };
            }
            known.items.extend(items.iter().cloned());
            // The newest ones. The window does the same.
            let extra = known.items.len().saturating_sub(super::media::MAX_ITEMS);
            known.items.drain(..extra);
        }
        let key = view_key(&self.id, terminal);
        let _ = app.emit_to("terminal", "term-media", MediaEvent { terminal_id: &key, session_id: session, items: &items, reset });
    }

    /// Tells the user about a session. Returns false if it isn't listed.
    fn notify<R: Runtime>(&self, app: &AppHandle<R>, session: &str, needs_you: bool) -> bool {
        let Some(session) = self.session(|id| id == session) else {
            return false;
        };
        if may_notify(&mut lock(&self.state).notified, &session.id, needs_you, Instant::now()) {
            crate::notify::dispatcher::on_remote(app, &session, needs_you);
        }
        let _ = lock(&self.state).send(&Request::Noticed { session: session.id });
        true
    }

    fn connected(&self, name: String, features: Vec<String>, out: mpsc::SyncSender<Vec<u8>>) {
        let mut st = lock(&self.state);
        st.status = Status::Connected;
        st.error = None;
        st.reported_name = Some(name);
        st.features = features;
        st.out = Some(out);
        st.looking = (None, None);
        st.early.clear();
        for id in st.viewers.keys() {
            let elsewhere = st.terminals.iter().any(|t| t.id == *id && t.imposed_size.is_some());
            let _ = st.send_attach(id, if elsewhere { Opened::Again } else { Opened::AgainAsOwner });
        }
        logging::log(&format!("REMOTE pc={} connected", self.id));
    }

    fn show(&self, id: &str, body: InvokeResponseBody) {
        let mut st = lock(&self.state);
        let gone = st.viewers.get(id).is_some_and(|v| v.channel.send(body).is_err());
        if gone {
            st.viewers.remove(id);
            let _ = st.send(&Request::Detach { id: id.to_string() });
        }
    }

    fn set_terminals<R: Runtime>(&self, app: &AppHandle<R>, terminals: Vec<RemoteTerm>) {
        let closed: Vec<String> = {
            let mut st = lock(&self.state);
            let closed = st
                .terminals
                .iter()
                .filter(|old| !terminals.iter().any(|t| t.id == old.id))
                .map(|old| old.id.clone())
                .collect();
            st.viewers.retain(|id, _| terminals.iter().any(|t| t.id == *id));
            st.media.retain(|id, _| terminals.iter().any(|t| t.id == *id));
            st.terminals = terminals;
            closed
        };
        if let Some(mgr) = app.try_state::<TermManager>() {
            for id in closed {
                mgr.forget_view(app, &view_key(&self.id, &id));
            }
        }
        self.emit(app);
    }
}

/// Whether one more notification may be shown, and if so, records it. A normal
/// dock never reaches these limits. A faulty one must not flood the user.
fn may_notify(shown: &mut Vec<(String, bool, Instant)>, session: &str, needs_you: bool, now: Instant) -> bool {
    shown.retain(|(_, _, at)| now.duration_since(*at) < Duration::from_secs(60));
    let repeated = shown
        .iter()
        .any(|(s, n, at)| s == session && *n == needs_you && now.duration_since(*at) < Duration::from_secs(3));
    if repeated || shown.len() >= MAX_NOTIFIED {
        return false;
    }
    shown.push((session.to_string(), needs_you, now));
    true
}

/// Windows' own `ssh`, where `ssh` alone is asked for. Git for Windows brings
/// another one, which can come first in the search path, and that one changes
/// backslashes in the command for the other PC.
fn program(name: &str) -> std::path::PathBuf {
    if name.eq_ignore_ascii_case("ssh") {
        if let Some(root) = std::env::var_os("SystemRoot") {
            let own = std::path::Path::new(&root).join(r"System32\OpenSSH\ssh.exe");
            if own.is_file() {
                return own;
            }
        }
    }
    name.into()
}

fn start(command: &[String]) -> std::io::Result<Child> {
    let mut cmd = Command::new(program(&command[0]));
    cmd.args(&command[1..]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
}

fn write_all(mut to: ChildStdin, rx: &mpsc::Receiver<Vec<u8>>) {
    while let Ok(bytes) = rx.recv() {
        if to.write_all(&bytes).and_then(|()| to.flush()).is_err() {
            return;
        }
    }
}

/// Ends the command with everything it started. The command can be a script
/// that runs ssh, and ssh alone would keep the connection and its streams open.
fn end(child: &mut Child) {
    if matches!(child.try_wait(), Ok(None)) {
        crate::refresh::fable::kill_tree(child);
    }
}

/// Reads one frame. Every piece counts as a sign of life, so a large replay
/// over a slow connection is not taken for a dead one.
fn read_frame(from: &mut impl Read, heard: &Mutex<Instant>) -> std::io::Result<Frame> {
    struct Listening<'a, T>(&'a mut T, &'a Mutex<Instant>);
    impl<T: Read> Read for Listening<'_, T> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(buf)?;
            *lock(self.1) = Instant::now();
            Ok(n)
        }
    }
    let mut from = Listening(from, heard);
    let mut header = [0u8; 5];
    from.read_exact(&mut header)?;
    let (len, kind) = frames::parse_header(header)?;
    if kind == frames::KIND_JSON && len > proto::MAX_REPORT {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "the message is too large"));
    }
    let mut body = vec![0u8; len];
    from.read_exact(&mut body)?;
    frames::decode_body(kind, body)
}

/// The first line with words that the command writes to standard error. The
/// rest is read and dropped, so the command never blocks on it.
fn first_error(mut from: ChildStderr) -> String {
    let mut text = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = from.read(&mut buf) {
        if n == 0 {
            break;
        }
        if text.len() < 4096 {
            text.extend_from_slice(&buf[..n]);
        }
    }
    let text = String::from_utf8_lossy(&text);
    let line = text.lines().map(str::trim).find(|l| l.chars().any(char::is_alphabetic)).unwrap_or_default();
    proto::clean(line, MAX_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flood_of_notifications_is_cut() {
        let (mut shown, t0) = (Vec::new(), Instant::now());
        assert!(may_notify(&mut shown, "a", true, t0));
        assert!(!may_notify(&mut shown, "a", true, t0 + Duration::from_secs(1)));
        assert!(may_notify(&mut shown, "a", false, t0 + Duration::from_secs(1)));
        assert!(may_notify(&mut shown, "a", true, t0 + Duration::from_secs(4)));
        let allowed = (0..100).filter(|i| may_notify(&mut shown, &format!("s{i}"), true, t0)).count();
        assert_eq!(allowed, MAX_NOTIFIED - 3);
        assert!(may_notify(&mut shown, "b", true, t0 + Duration::from_secs(70)));
    }
}
