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
// Typing fails in between, so no keystroke is kept and sent later.

use super::proto::{self, Opened, Preamble, RemoteTerm, Report, Request, DEAD_AFTER, MAX_INPUT, PING_EVERY, PROTOCOL};
use super::{view_key, RemotePc};
use crate::logging;
use crate::ptyhost::proto::{self as frames, Frame};
use crate::term::size::Grid;
use crate::term::TermManager;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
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

/// The most of the command's error output that is kept.
const MAX_ERROR: usize = 300;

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
    pub status: Status,
    /// Why the last attempt failed, in the command's own words.
    pub error: Option<String>,
    /// When the PC last sent anything, in epoch ms. `None` before the first
    /// connection. Kept up to date only while the PC is not connected.
    pub last_contact: Option<i64>,
    pub terminals: Vec<TermView>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TermView {
    /// What `term_select` takes to show this terminal.
    pub key: String,
    #[serde(flatten)]
    pub term: RemoteTerm,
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
    terminals: Vec<RemoteTerm>,
    viewers: HashMap<String, View>,
    /// Frames for the other dock, while connected.
    out: Option<mpsc::Sender<Vec<u8>>>,
}

struct Link {
    pc: RemotePc,
    state: Mutex<State>,
    /// Ends the pause before the next attempt.
    retry: (Mutex<bool>, Condvar),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn not_reachable() -> String {
    "That PC isn't reachable right now.".to_string()
}

/// Managed state: the connections to all configured PCs.
pub struct RemoteManager {
    links: Vec<Arc<Link>>,
}

impl RemoteManager {
    pub fn new(pcs: Vec<RemotePc>) -> Self {
        let mut links: Vec<Arc<Link>> = Vec::new();
        for pc in pcs {
            if !pc.is_valid() || links.iter().any(|l| l.pc.id == pc.id) {
                logging::log("REMOTE ignored an entry of remotePcs: its id or command is unusable");
                continue;
            }
            links.push(Arc::new(Link {
                pc,
                state: Mutex::new(State {
                    status: Status::Connecting,
                    error: None,
                    last_contact: None,
                    reported_name: None,
                    terminals: Vec::new(),
                    viewers: HashMap::new(),
                    out: None,
                }),
                retry: Default::default(),
            }));
        }
        RemoteManager { links }
    }

    /// Starts one connection for each PC.
    pub fn start<R: Runtime>(&self, app: &AppHandle<R>) {
        for link in &self.links {
            let (link, app) = (link.clone(), app.clone());
            std::thread::spawn(move || link.run(&app));
        }
    }

    pub fn list(&self) -> Vec<PcView> {
        self.links.iter().map(|l| l.view()).collect()
    }

    fn link(&self, pc: &str) -> Result<&Arc<Link>, String> {
        self.links.iter().find(|l| l.pc.id == pc).ok_or_else(|| "That PC isn't set up.".to_string())
    }

    /// Whether `key` names a terminal that another PC lists.
    pub fn contains(&self, key: &str) -> bool {
        self.links.iter().any(|l| lock(&l.state).terminals.iter().any(|t| view_key(&l.pc.id, &t.id) == key))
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
        if st.viewers.remove(id).is_some() {
            let _ = st.send(&Request::Detach { id: id.to_string() });
        }
        Ok(())
    }

    pub fn write(&self, pc: &str, id: &str, data: &str) -> Result<(), String> {
        let st = lock(&self.link(pc)?.state);
        for part in data.as_bytes().chunks(MAX_INPUT) {
            st.send_bytes(frames::encode(&Frame::Input { id: id.to_string(), data: part.to_vec() }))?;
        }
        Ok(())
    }

    pub fn resize(&self, pc: &str, id: &str, grid: Grid) -> Result<(), String> {
        let mut st = lock(&self.link(pc)?.state);
        if let Some(v) = st.viewers.get_mut(id) {
            v.grid = grid;
        }
        // A size that can't be sent now goes with the next attach.
        let _ = st.send(&Request::Resize { id: id.to_string(), rows: grid.0, cols: grid.1 });
        Ok(())
    }

    /// The user works with this terminal here, so this dock decides its size.
    pub fn mark_used(&self, pc: &str, id: &str) -> Result<(), String> {
        lock(&self.link(pc)?.state).send(&Request::Used { id: id.to_string() })
    }

    /// Tries to connect now instead of after the pause.
    pub fn reconnect(&self, pc: &str) -> Result<(), String> {
        let link = self.link(pc)?;
        *lock(&link.retry.0) = true;
        link.retry.1.notify_all();
        Ok(())
    }
}

impl State {
    fn send_bytes(&self, bytes: Vec<u8>) -> Result<(), String> {
        self.out.as_ref().and_then(|tx| tx.send(bytes).ok()).ok_or_else(not_reachable)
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

impl Link {
    fn view(&self) -> PcView {
        let st = lock(&self.state);
        let name = Some(self.pc.name.trim().to_string())
            .filter(|n| !n.is_empty())
            .or_else(|| st.reported_name.clone())
            .unwrap_or_else(|| self.pc.id.clone());
        PcView {
            id: self.pc.id.clone(),
            name,
            status: st.status,
            error: st.error.clone(),
            last_contact: st.last_contact,
            terminals: st
                .terminals
                .iter()
                .map(|t| TermView { key: view_key(&self.pc.id, &t.id), term: t.clone() })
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
        out: mpsc::Sender<Vec<u8>>,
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
            let _ = out.send(proto::encode(&Request::Ping));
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
        loop {
            let ended = self.connect(app);
            {
                let mut st = lock(&self.state);
                st.out = None;
                st.status = Status::Unreachable;
                st.error = Some(ended.reason);
            }
            // The reason can hold text from the other PC, so it is shown, but
            // only the fact is logged.
            if ended.was_connected || failures == 0 {
                logging::log(&format!("REMOTE pc={} not reachable, trying again", self.pc.id));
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
        let mut child = match start(&self.pc.command) {
            Ok(c) => c,
            Err(e) => return failed(format!("Couldn't start {}: {e}", self.pc.command[0])),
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
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || write_all(stdin, &rx));
        let heard = Arc::new(Mutex::new(Instant::now()));
        let child = Arc::new(Mutex::new(child));
        let over = self.watch(child.clone(), heard.clone(), tx.clone());

        let _ = tx.send(proto::encode(&Request::Hello { protocol: PROTOCOL, features: Vec::new() }));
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
        out: mpsc::Sender<Vec<u8>>,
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
                let Ok(Report::Hello { protocol, name, .. }) = serde_json::from_slice(body) else {
                    return Err("The other dock didn't greet first.".to_string());
                };
                if protocol != PROTOCOL {
                    return Err(format!(
                        "The dock there speaks version {protocol} and this one version {PROTOCOL}. Update the older one."
                    ));
                }
                *was_connected = true;
                self.connected(name, out.clone());
                self.emit(app);
                continue;
            }
            lock(&self.state).last_contact = Some(chrono::Utc::now().timestamp_millis());
            match frame {
                Frame::Output { id, data } => {
                    self.show(&id, InvokeResponseBody::Raw(data));
                }
                Frame::Json(body) => match serde_json::from_slice(&body) {
                    Ok(Report::Terminals { terminals }) => self.set_terminals(app, terminals),
                    // The window clears the terminal when it gets text instead
                    // of bytes.
                    Ok(Report::Replay { id }) => {
                        self.show(&id, InvokeResponseBody::Json("\"clear\"".to_string()));
                    }
                    Ok(Report::Hello { .. } | Report::Ping) | Err(_) => {}
                },
                Frame::Input { .. } => {}
            }
        }
        Ok(())
    }

    fn connected(&self, name: String, out: mpsc::Sender<Vec<u8>>) {
        let mut st = lock(&self.state);
        st.status = Status::Connected;
        st.error = None;
        st.reported_name = Some(name);
        st.out = Some(out);
        for id in st.viewers.keys() {
            let elsewhere = st.terminals.iter().any(|t| t.id == *id && t.imposed_size.is_some());
            let _ = st.send_attach(id, if elsewhere { Opened::Again } else { Opened::AgainAsOwner });
        }
        logging::log(&format!("REMOTE pc={} connected", self.pc.id));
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
            st.terminals = terminals;
            closed
        };
        if let Some(mgr) = app.try_state::<TermManager>() {
            for id in closed {
                mgr.forget_view(app, &view_key(&self.pc.id, &id));
            }
        }
        self.emit(app);
    }
}

fn start(command: &[String]) -> std::io::Result<Child> {
    let mut cmd = Command::new(&command[0]);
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
    frames::read_frame(&mut Listening(from, heard))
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
    line.chars().take(MAX_ERROR).collect()
}
