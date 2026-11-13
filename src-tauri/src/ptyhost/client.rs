// The UI's side of the PTY host: finds running hosts, starts this build's host
// when it is needed, and talks to every host over its named pipe.
//
// Several hosts can run at once. A build whose host code changed gets a new
// build id (see `proto::BUILD_ID`), so it starts a new host for new terminals,
// while the older host keeps the terminals it already holds until they close.
// The UI connects to all of them, and `term::TermManager` remembers which host
// holds each terminal.
//
// Calls from the rest of the UI are synchronous, like the rest of
// `TermManager`. Each connection has a reader task and a writer task on
// Tauri's async runtime. A synchronous request queues its frame and waits on a
// std channel for the reply, so it must not be made from inside an async task.
// Commands that are async move their terminal calls to `spawn_blocking`.

use super::proto::{self, Frame, FromHost, TermEntry, ToHost};
use crate::logging;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::ipc::{Channel, InvokeResponseBody};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

/// The host program's file name, beside `claudedock.exe` in a build folder and
/// in its install folder.
pub const HOST_EXE: &str = "claude-dock-pty-host.exe";

/// Protocol versions this UI can drive. See the compatibility rule in `proto`.
const SUPPORTED_PROTOCOLS: &[u32] = &[1];

/// How long a request waits for its reply. Spawning a shell takes well under a
/// second, so this only bounds a host that is running but stuck.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait for a freshly started host to open its pipe.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// Windows' ERROR_PIPE_BUSY: every instance of the pipe is serving a client.
const ERROR_PIPE_BUSY: i32 = 231;

/// Something a host reported that the terminal manager must act on.
pub enum HostEvent {
    /// A terminal's program exited.
    Exited { build: String, id: String, code: u32 },
    /// The connection to a host closed. Unless the UI asked the host to shut
    /// down, the host has crashed or was killed, and its terminals are gone.
    Lost { build: String },
}

type EventSink = Arc<dyn Fn(HostEvent) + Send + Sync>;

static NEXT_REQ: AtomicU64 = AtomicU64::new(1);

/// One connected host.
pub struct HostConn {
    pub build: String,
    pub pid: u32,
    outbox: UnboundedSender<Vec<u8>>,
    /// Requests waiting for their reply, by request id.
    pending: Mutex<HashMap<u64, mpsc::Sender<FromHost>>>,
    /// The viewport's output channel for each subscribed terminal.
    channels: Mutex<HashMap<String, Attached>>,
    alive: AtomicBool,
}

/// One terminal's viewport channel, and the state of its latest attach.
struct Attached {
    channel: Channel<InvokeResponseBody>,
    replay: ReplayGate,
}

/// Decides which output frames reach a channel that has just attached.
///
/// A viewport can attach while an earlier subscription to the same terminal
/// is still live, for example after a webview reload. Output frames the host
/// sent for the earlier subscription can then arrive after the new channel is
/// registered, and the replay ring that follows contains the same bytes. So
/// from the attach until the `Subscribed` reply, output is held back, and only
/// the last frame held is kept. The host sends the ring and then `Subscribed`
/// while holding the lock its reader thread needs for live output, so nothing
/// arrives between them: the last frame held is the ring. Public so the host's
/// end-to-end test in tests/pty_host.rs can check it against a real host.
#[derive(Debug, Default)]
pub struct ReplayGate {
    /// The request id of the `Subscribe` being waited on.
    awaiting: Option<u64>,
    held: Option<Vec<u8>>,
}

impl ReplayGate {
    pub fn waiting_for(req: u64) -> Self {
        ReplayGate { awaiting: Some(req), held: None }
    }

    /// The bytes to send now for one output frame, or `None` to send nothing.
    pub fn output(&mut self, data: Vec<u8>) -> Option<Vec<u8>> {
        if self.awaiting.is_some() {
            self.held = Some(data);
            return None;
        }
        Some(data)
    }

    /// The replay ring to send when `Subscribed` for request `req` arrives, if
    /// this gate was waiting for it. Output passes straight through afterwards.
    pub fn subscribed(&mut self, req: u64) -> Option<Vec<u8>> {
        if self.awaiting != Some(req) {
            return None;
        }
        self.awaiting = None;
        self.held.take().filter(|ring| !ring.is_empty())
    }
}

impl HostConn {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn send(&self, msg: &ToHost) -> Result<(), String> {
        if !self.is_alive() {
            return Err(host_gone());
        }
        self.outbox
            .send(proto::encode_json(msg))
            .map_err(|_| host_gone())
    }

    /// Sends a request built from a fresh request id and waits for its reply.
    /// An `Error` reply becomes `Err` with the host's message.
    fn request(&self, make: impl FnOnce(u64) -> ToHost) -> Result<FromHost, String> {
        let req = NEXT_REQ.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        lock(&self.pending).insert(req, tx);
        if let Err(e) = self.send(&make(req)) {
            lock(&self.pending).remove(&req);
            return Err(e);
        }
        match rx.recv_timeout(REPLY_TIMEOUT) {
            Ok(FromHost::Error { message, .. }) => Err(message),
            Ok(reply) => Ok(reply),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.pending).remove(&req);
                Err("The terminal host did not answer in time.".to_string())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(host_gone()),
        }
    }

    /// Starts `program` in a new terminal and returns the shell's process id.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        &self,
        id: &str,
        program: &str,
        cwd: &str,
        env: Vec<(String, String)>,
        rows: u16,
        cols: u16,
        meta: serde_json::Value,
    ) -> Result<u32, String> {
        match self.request(|req| ToHost::Spawn {
            req,
            id: id.to_string(),
            program: program.to_string(),
            args: Vec::new(),
            cwd: cwd.to_string(),
            env,
            rows,
            cols,
            meta,
        })? {
            FromHost::Spawned { shell_pid, .. } => Ok(shell_pid),
            other => Err(unexpected(&other)),
        }
    }

    pub fn list(&self) -> Result<Vec<TermEntry>, String> {
        match self.request(|req| ToHost::List { req })? {
            FromHost::Listed { terminals, .. } => Ok(terminals),
            other => Err(unexpected(&other)),
        }
    }

    pub fn close(&self, id: &str) -> Result<(), String> {
        lock(&self.channels).remove(id);
        match self.request(|req| ToHost::Close { req, id: id.to_string() })? {
            FromHost::Closed { .. } => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    /// Writes keystrokes to a terminal, verbatim.
    pub fn input(&self, id: &str, data: &[u8]) -> Result<(), String> {
        if !self.is_alive() {
            return Err(host_gone());
        }
        self.outbox
            .send(proto::encode(&Frame::Input { id: id.to_string(), data: data.to_vec() }))
            .map_err(|_| host_gone())
    }

    pub fn resize(&self, id: &str, rows: u16, cols: u16) -> Result<(), String> {
        self.send(&ToHost::Resize { id: id.to_string(), rows, cols })
    }

    pub fn set_meta(&self, id: &str, meta: serde_json::Value) {
        let _ = self.send(&ToHost::SetMeta { id: id.to_string(), meta });
    }

    /// Streams a terminal's output into the viewport's `channel`: the replay
    /// ring first, then live output. The channel is registered before the
    /// request goes out, so the ring cannot arrive before it. Attaching again,
    /// as a reloaded viewport does, replaces the channel and replays again;
    /// `ReplayGate` keeps the earlier subscription's output out of the new
    /// channel.
    pub fn attach(&self, id: &str, channel: Channel<InvokeResponseBody>) -> Result<(), String> {
        let req = NEXT_REQ.fetch_add(1, Ordering::Relaxed);
        // `Subscribe` is queued under the `channels` lock, as `deliver` queues
        // `Unsubscribe`, so the host always gets the two in the order the map
        // changed. Otherwise a stale `Unsubscribe` could overtake this request
        // and end the new subscription. Queuing never blocks.
        let mut map = lock(&self.channels);
        map.insert(id.to_string(), Attached { channel, replay: ReplayGate::waiting_for(req) });
        self.send(&ToHost::Subscribe { req, id: id.to_string() })
    }

    /// Asks the host to close every terminal and exit, then waits up to
    /// `timeout` for the connection to close. Used by "Quit and close
    /// terminals", so the shells are gone before the UI exits.
    pub fn shutdown(&self, timeout: Duration) {
        if self.send(&ToHost::Shutdown).is_err() {
            return;
        }
        let deadline = Instant::now() + timeout;
        while self.is_alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Asks the host to exit without waiting. For a host from an older build
    /// that holds no terminal this UI shows any more. The host's own idle
    /// rule cannot end it, because this UI stays connected.
    pub fn retire(&self) {
        let _ = self.send(&ToHost::Shutdown);
    }

    /// Delivers one frame from the host. Runs on the connection's reader task.
    fn deliver(&self, frame: Frame, events: &EventSink) {
        match frame {
            Frame::Output { id, data } => {
                // The send happens under the `channels` lock, so a frame and
                // the ring released by `Subscribed` can never swap places.
                let mut map = lock(&self.channels);
                let delivered = match map.get_mut(&id) {
                    Some(att) => match att.replay.output(data) {
                        Some(bytes) => att.channel.send(InvokeResponseBody::Raw(bytes)).is_ok(),
                        None => true,
                    },
                    None => false,
                };
                if !delivered {
                    // The viewport went away (a reload), or this is output of
                    // a subscription nobody wants any more. Stop the stream,
                    // so the host answers cursor queries again until the next
                    // attach. Queued under the lock: see `attach`.
                    map.remove(&id);
                    let _ = self.send(&ToHost::Unsubscribe { id });
                }
            }
            Frame::Json(body) => match serde_json::from_slice::<FromHost>(&body) {
                Ok(FromHost::Exited { id, code }) => events(HostEvent::Exited { build: self.build.clone(), id, code }),
                Ok(FromHost::Subscribed { req, id }) => {
                    let mut map = lock(&self.channels);
                    if let Some(att) = map.get_mut(&id) {
                        if let Some(ring) = att.replay.subscribed(req) {
                            if att.channel.send(InvokeResponseBody::Raw(ring)).is_err() {
                                map.remove(&id);
                            }
                        }
                    }
                }
                Ok(reply) => {
                    if let Some(tx) = reply_req(&reply).and_then(|req| lock(&self.pending).remove(&req)) {
                        let _ = tx.send(reply);
                    } else if let FromHost::Error { req, .. } = reply {
                        // A `Subscribe` failed, because the terminal is gone.
                        // Nothing waits on that reply, so forget the attach.
                        lock(&self.channels).retain(|_, att| att.replay.awaiting != Some(req));
                    }
                }
                // A message from a newer host that this UI does not know.
                Err(_) => {}
            },
            Frame::Input { .. } => {}
        }
    }
}

/// The request id a reply answers, if it answers one.
fn reply_req(reply: &FromHost) -> Option<u64> {
    match reply {
        FromHost::HelloOk { req, .. }
        | FromHost::Spawned { req, .. }
        | FromHost::Listed { req, .. }
        | FromHost::Subscribed { req, .. }
        | FromHost::Closed { req, .. }
        | FromHost::Error { req, .. } => Some(*req),
        FromHost::Exited { .. } => None,
    }
}

fn host_gone() -> String {
    "The terminal host is no longer running.".to_string()
}

fn unexpected(reply: &FromHost) -> String {
    format!("The terminal host sent an unexpected reply: {reply:?}")
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Runs a future on Tauri's runtime and waits for its result. The caller must
/// not be an async task, because this blocks its thread. Fails if the runtime
/// drops the task, which can happen while the app shuts down.
fn run<T: Send + 'static>(
    fut: impl std::future::Future<Output = Result<T, String>> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    tauri::async_runtime::spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx.recv()
        .unwrap_or_else(|_| Err("The async runtime is shutting down.".to_string()))
}

async fn read_frame<R: AsyncReadExt + Unpin>(r: &mut R) -> std::io::Result<Frame> {
    let mut header = [0u8; 5];
    r.read_exact(&mut header).await?;
    let (len, kind) = proto::parse_header(header)?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    proto::decode_body(kind, body)
}

/// Opens a host's pipe, retrying while it is busy or not yet created, until
/// `deadline`.
async fn open_pipe(pipe: &str, deadline: Instant) -> std::io::Result<NamedPipeClient> {
    loop {
        match ClientOptions::new().open(pipe) {
            Ok(client) => return Ok(client),
            Err(e) if Instant::now() < deadline
                && (e.raw_os_error() == Some(ERROR_PIPE_BUSY)
                    || e.kind() == std::io::ErrorKind::NotFound) =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Connects to the host with build id `build`, says hello, and starts the
/// connection's reader and writer tasks.
async fn connect(build: String, deadline: Instant, events: EventSink) -> Result<Arc<HostConn>, String> {
    let pipe = proto::pipe_name(&build);
    let client = open_pipe(&pipe, deadline)
        .await
        .map_err(|e| format!("Couldn't connect to the terminal host on {pipe}: {e}"))?;
    let (mut rd, mut wr) = tokio::io::split(client);

    wr.write_all(&proto::encode_json(&ToHost::Hello { req: 0, protocol: proto::PROTOCOL }))
        .await
        .map_err(|e| format!("Couldn't greet the terminal host: {e}"))?;
    // The host may broadcast an `Exited` to this connection before it answers
    // the greeting, so skip anything that is not `HelloOk`. Such an exit is not
    // lost: the terminal is then listed with `alive` false.
    let greeting = async {
        loop {
            match read_frame(&mut rd).await {
                Ok(Frame::Json(body)) => {
                    if let Ok(FromHost::HelloOk { protocol, build, pid, .. }) = serde_json::from_slice(&body) {
                        return Ok((protocol, build, pid));
                    }
                }
                Ok(_) => {}
                Err(e) => return Err(format!("The terminal host closed the connection: {e}")),
            }
        }
    };
    let (protocol, host_build, pid) = tokio::time::timeout(REPLY_TIMEOUT, greeting)
        .await
        .map_err(|_| "The terminal host did not answer its greeting.".to_string())??;
    if !SUPPORTED_PROTOCOLS.contains(&protocol) {
        return Err(format!(
            "The terminal host on {pipe} speaks protocol {protocol}, which this version cannot drive."
        ));
    }
    if host_build != build {
        return Err(format!("The host on {pipe} reports build {host_build}."));
    }

    let (tx, mut rx) = unbounded_channel::<Vec<u8>>();
    let conn = Arc::new(HostConn {
        build: build.clone(),
        pid,
        outbox: tx,
        pending: Mutex::new(HashMap::new()),
        channels: Mutex::new(HashMap::new()),
        alive: AtomicBool::new(true),
    });
    tauri::async_runtime::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if wr.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    {
        let conn = conn.clone();
        tauri::async_runtime::spawn(async move {
            while let Ok(frame) = read_frame(&mut rd).await {
                conn.deliver(frame, &events);
            }
            conn.alive.store(false, Ordering::Release);
            // Dropping the senders wakes every waiting request with an error.
            lock(&conn.pending).clear();
            lock(&conn.channels).clear();
            logging::log(&format!("PTYHOST lost build={} pid={}", conn.build, conn.pid));
            events(HostEvent::Lost { build: conn.build.clone() });
        });
    }
    logging::log(&format!("PTYHOST connected build={build} pid={pid} protocol={protocol}"));
    Ok(conn)
}

/// The build ids of every host serving a pipe with this build's prefix.
fn running_builds() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(r"\\.\pipe\") else {
        return Vec::new();
    };
    let mut builds: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let build = name.strip_prefix(proto::PIPE_PREFIX)?.to_string();
            is_build_id(&build).then_some(build)
        })
        .collect();
    builds.sort();
    builds.dedup();
    builds
}

/// Whether `s` has the shape `build.rs` gives a build id: 16 lowercase hex
/// digits. Other pipes that happen to share the prefix are ignored.
fn is_build_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The folder that holds installed copies of the dock's programs:
/// `%LOCALAPPDATA%\ClaudeDock`, or `%LOCALAPPDATA%\ClaudeDock-dev` for a debug
/// build, so the two builds never share a host.
pub fn install_root() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    let name = if cfg!(debug_assertions) { "ClaudeDock-dev" } else { "ClaudeDock" };
    Some(PathBuf::from(base).join(name))
}

/// The installed copy of this build's host, copied there from beside the
/// running exe if it is not there yet. The host runs from that copy, so a
/// running host never locks a file in a build folder, and a host that keeps
/// running after an upgrade keeps its own file.
fn installed_host() -> Result<PathBuf, String> {
    let root = install_root().ok_or("LOCALAPPDATA is not set.")?;
    let dir = root.join("host").join(proto::BUILD_ID);
    let exe = dir.join(HOST_EXE);
    if exe.is_file() {
        return Ok(exe);
    }
    let src = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(HOST_EXE)))
        .filter(|p| p.is_file())
        .ok_or_else(|| format!("{HOST_EXE} is missing beside the dock's exe. Rebuild all binaries."))?;
    check_build_id(&src)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    // Copy under a temporary name, then rename, so a half-written copy is
    // never started.
    let tmp = dir.join(format!("{HOST_EXE}.{}.tmp", std::process::id()));
    std::fs::copy(&src, &tmp).map_err(|e| format!("Couldn't copy {HOST_EXE}: {e}"))?;
    if let Err(e) = std::fs::rename(&tmp, &exe) {
        let _ = std::fs::remove_file(&tmp);
        if !exe.is_file() {
            return Err(format!("Couldn't install {HOST_EXE}: {e}"));
        }
    }
    logging::log(&format!("PTYHOST installed {}", exe.display()));
    Ok(exe)
}

/// Checks that the host program at `exe` was built with this UI. A mismatch
/// means only some binaries were rebuilt, and that host would serve a
/// different pipe from the one this UI looks for.
fn check_build_id(exe: &Path) -> Result<(), String> {
    let out = std::process::Command::new(exe)
        .arg("--build-id")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't run {}: {e}", exe.display()))?;
    let got = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if got == proto::BUILD_ID {
        Ok(())
    } else {
        Err(format!(
            "{} has build id {got:?}, but this dock expects {}. Rebuild all binaries.",
            exe.display(),
            proto::BUILD_ID
        ))
    }
}

/// Starts the installed host. The host's `--detach` step starts the real host
/// and exits, so the host is not this process's child, and a tool that ends
/// the UI with its child processes leaves the host running. See `detach` in
/// src/bin/claude-dock-pty-host.rs. The working folder is the host's install
/// folder, so the host never keeps a project folder in use. The host's log
/// says whether it could leave this process's job object.
fn launch_host(exe: &Path, log: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--detach")
        .arg("--log")
        .arg(log)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    let status = cmd
        .status()
        .map_err(|e| format!("Couldn't start the terminal host: {e}"))?;
    if !status.success() {
        return Err(format!(
            "The terminal host's launcher failed ({status}). See {}.",
            log.display()
        ));
    }
    logging::log("PTYHOST launcher started the host");
    Ok(())
}

/// Every host this UI is connected to.
pub struct Hosts {
    conns: Mutex<Vec<Arc<HostConn>>>,
    events: EventSink,
    /// Where a host started by this UI writes its log.
    log_path: PathBuf,
    /// Held while this build's host is being started, so two terminals
    /// created at once cannot start two hosts.
    start_lock: Mutex<()>,
}

impl Hosts {
    pub fn new(log_path: PathBuf, events: impl Fn(HostEvent) + Send + Sync + 'static) -> Self {
        Hosts {
            conns: Mutex::new(Vec::new()),
            events: Arc::new(events),
            log_path,
            start_lock: Mutex::new(()),
        }
    }

    /// Connects to every running host this UI is not yet connected to, and
    /// returns the new connections. A host that cannot be driven is logged
    /// and left alone; its terminals keep running, but this UI cannot show
    /// them.
    pub fn connect_running(&self) -> Vec<Arc<HostConn>> {
        let known: Vec<String> = lock(&self.conns)
            .iter()
            .filter(|c| c.is_alive())
            .map(|c| c.build.clone())
            .collect();
        let mut added = Vec::new();
        for build in running_builds() {
            if known.contains(&build) {
                continue;
            }
            let events = self.events.clone();
            let deadline = Instant::now() + Duration::from_secs(2);
            match run(connect(build.clone(), deadline, events)) {
                Ok(conn) => added.push(conn),
                Err(e) => logging::log(&format!("PTYHOST skip build={build}: {e}")),
            }
        }
        lock(&self.conns).extend(added.iter().cloned());
        added
    }

    /// The connection to this build's own host, which takes every new
    /// terminal. Starts the host if it is not running.
    pub fn own(&self) -> Result<Arc<HostConn>, String> {
        if let Some(c) = self.find(proto::BUILD_ID) {
            return Ok(c);
        }
        let _guard = lock(&self.start_lock);
        if let Some(c) = self.find(proto::BUILD_ID) {
            return Ok(c);
        }
        let deadline = Instant::now() + START_TIMEOUT;
        // A host of this build may be running already, for example one an
        // earlier UI started and this UI has not connected to yet.
        if !running_builds().iter().any(|b| b == proto::BUILD_ID) {
            let exe = installed_host()?;
            launch_host(&exe, &self.log_path)?;
        }
        let conn = run(connect(proto::BUILD_ID.to_string(), deadline, self.events.clone()))?;
        let mut conns = lock(&self.conns);
        conns.retain(|c| c.is_alive());
        conns.push(conn.clone());
        Ok(conn)
    }

    fn find(&self, build: &str) -> Option<Arc<HostConn>> {
        lock(&self.conns)
            .iter()
            .find(|c| c.build == build && c.is_alive())
            .cloned()
    }

    /// Every live connection.
    pub fn all(&self) -> Vec<Arc<HostConn>> {
        lock(&self.conns).iter().filter(|c| c.is_alive()).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_ids_have_the_shape_build_rs_gives_them() {
        assert!(is_build_id(proto::BUILD_ID));
        assert!(is_build_id("0123456789abcdef"));
        assert!(!is_build_id("test-1234"));
        assert!(!is_build_id("0123456789ABCDEF"));
        assert!(!is_build_id("0123456789abcde"));
    }

    #[test]
    fn replay_gate_drops_stale_output_and_sends_the_ring_once() {
        let mut gate = ReplayGate::waiting_for(7);
        // Output from an earlier subscription, then the ring, both before
        // `Subscribed`: only the ring may reach the channel.
        assert_eq!(gate.output(b"stale".to_vec()), None);
        assert_eq!(gate.output(b"ring".to_vec()), None);
        // A `Subscribed` for some other request releases nothing.
        assert_eq!(gate.subscribed(6), None);
        assert_eq!(gate.subscribed(7), Some(b"ring".to_vec()));
        // Live output passes straight through afterwards.
        assert_eq!(gate.output(b"live".to_vec()), Some(b"live".to_vec()));
        assert_eq!(gate.subscribed(7), None);
    }

    #[test]
    fn replay_gate_sends_nothing_for_an_empty_ring() {
        let mut gate = ReplayGate::waiting_for(1);
        assert_eq!(gate.output(Vec::new()), None);
        assert_eq!(gate.subscribed(1), None);
        assert_eq!(gate.output(b"x".to_vec()), Some(b"x".to_vec()));
    }

    #[test]
    fn every_reply_but_exited_answers_a_request() {
        assert_eq!(reply_req(&FromHost::Closed { req: 4, id: "t".into() }), Some(4));
        assert_eq!(reply_req(&FromHost::Error { req: 9, message: String::new() }), Some(9));
        assert_eq!(reply_req(&FromHost::Exited { id: "t".into(), code: 0 }), None);
    }
}
