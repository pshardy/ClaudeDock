// The PTY host's server: owns every dock terminal's ConPTY and serves the UI
// over a named pipe. Compiled only into `claude-dock-pty-host.exe`.
//
// The host exists so that dock terminals survive a restart of the UI process,
// which is how the release build is upgraded. It therefore decides as little
// as possible. The UI chooses each terminal's id, program, environment and
// size, and stores its own display state in each terminal's opaque `meta`.
// The host spawns, pumps output into the replay ring and to subscribers,
// writes input, resizes, closes, and reports exits.
//
// Threads. A single-thread tokio runtime runs the pipe accept loop and one task
// per connected UI. Each terminal has a reader thread, which pumps PTY output,
// and a waiter thread, which blocks on the shell's exit, the same as the UI did
// before the host existed. Spawning and closing run on tokio's blocking pool,
// because `CreateProcess` and `ClosePseudoConsole` can take tens of
// milliseconds.
//
// Lock order: `Host.terms`, then a terminal's `io`, then its `writer`. The
// `clients` map is a leaf lock. No lock is held across an `.await`.
//
// Lifetime. The host exits when it has held no terminals and had no connected
// UI for `idle_exit` (10 seconds by default), or when the UI sends `Shutdown`.
// It never exits while a terminal exists, whether or not a UI is connected.

use crate::dsr::{self, DsrScanner};
use crate::proto::{self, Frame, FromHost, TermEntry, ToHost};
use crate::ring::RingBuf;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

/// Encoded frames waiting to be written to one connected UI.
type Outbox = UnboundedSender<Vec<u8>>;

/// The PTY's single input handle (`take_writer` works only once). Keystrokes
/// from the UI and the reader thread's cursor-query answers share it. `close`
/// takes the writer out first, so ConPTY can flush and tear down even while
/// the reader still holds a clone of the `Arc`.
type SharedWriter = Arc<Mutex<Option<Box<dyn Write + Send>>>>;

/// Appends timestamped lines to the host's log file, if one was given.
#[derive(Clone)]
pub struct Logger(Option<Arc<Mutex<std::fs::File>>>);

impl Logger {
    pub fn open(path: Option<&std::path::Path>) -> Self {
        let file = path.and_then(|p| {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            std::fs::OpenOptions::new().create(true).append(true).open(p).ok()
        });
        Logger(file.map(|f| Arc::new(Mutex::new(f))))
    }

    pub fn log(&self, msg: &str) {
        let Some(file) = &self.0 else {
            return;
        };
        let line = format!("[{}] {msg}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"));
        let mut f = file.lock().unwrap_or_else(|p| p.into_inner());
        let _ = f.write_all(line.as_bytes());
    }
}

/// Output state shared by a terminal's reader thread and the subscribe path.
struct TermIo {
    ring: RingBuf,
    /// Connections that receive this terminal's live output, by connection id.
    subscribers: Vec<(u64, Outbox)>,
    /// Finds cursor-position queries while nobody is subscribed, so the reader
    /// can answer them itself. Reset when a subscriber arrives, because its
    /// xterm.js answers from then on.
    dsr: DsrScanner,
}

/// The parts of a terminal that change after it is spawned.
struct Status {
    alive: bool,
    exit_code: Option<u32>,
    meta: serde_json::Value,
}

struct Term {
    shell_pid: u32,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    writer: SharedWriter,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    io: Arc<Mutex<TermIo>>,
    status: Mutex<Status>,
}

pub struct Host {
    terms: Mutex<HashMap<String, Arc<Term>>>,
    /// Every connected UI, so `Exited` reaches all of them.
    clients: Mutex<HashMap<u64, Outbox>>,
    next_client: AtomicU64,
    /// When the host last became empty: no terminals and no connections.
    /// `None` while it holds either.
    idle_since: Mutex<Option<Instant>>,
    log: Logger,
}

impl Host {
    pub fn new(log: Logger) -> Arc<Self> {
        Arc::new(Host {
            terms: Mutex::new(HashMap::new()),
            clients: Mutex::new(HashMap::new()),
            next_client: AtomicU64::new(1),
            idle_since: Mutex::new(Some(Instant::now())),
            log,
        })
    }

    fn update_idle(&self) {
        let empty = self.terms.lock().unwrap_or_else(|p| p.into_inner()).is_empty()
            && self.clients.lock().unwrap_or_else(|p| p.into_inner()).is_empty();
        let mut idle = self.idle_since.lock().unwrap_or_else(|p| p.into_inner());
        match (empty, idle.is_some()) {
            (true, false) => *idle = Some(Instant::now()),
            (false, true) => *idle = None,
            _ => {}
        }
    }

    fn idle_for(&self) -> Option<Duration> {
        self.idle_since
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .map(|t| t.elapsed())
    }

    fn term(&self, id: &str) -> Option<Arc<Term>> {
        self.terms.lock().unwrap_or_else(|p| p.into_inner()).get(id).cloned()
    }

    fn broadcast(&self, msg: &FromHost) {
        let frame = proto::encode_json(msg);
        for tx in self.clients.lock().unwrap_or_else(|p| p.into_inner()).values() {
            let _ = tx.send(frame.clone());
        }
    }

    /// Starts `program` in a new pseudo-terminal and registers it under `id`.
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        self: &Arc<Self>,
        id: String,
        program: &str,
        args: &[String],
        cwd: &str,
        env: &[(String, String)],
        rows: u16,
        cols: u16,
        meta: serde_json::Value,
    ) -> Result<u32, String> {
        if id.is_empty() || self.term(&id).is_some() {
            return Err(format!("Terminal id {id:?} is empty or already in use."));
        }
        let pair = native_pty_system()
            .openpty(PtySize { rows: rows.max(1), cols: cols.max(1), pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("Couldn't open a pseudo-terminal: {e}"))?;
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        cmd.cwd(cwd);
        // The UI sends the whole environment. Nothing of the host's own
        // environment reaches the shell, so all policy stays in the UI.
        cmd.env_clear();
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("Couldn't start {program}: {e}"))?;
        // Drop the slave now. A lingering slave handle keeps the ConPTY pipe
        // writable, and the reader would never see EOF after the shell exits.
        drop(pair.slave);

        let shell_pid = child
            .process_id()
            .ok_or_else(|| "Shell started but reported no PID.".to_string())?;
        let killer = child.clone_killer();
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("Couldn't read from the terminal: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("Couldn't write to the terminal: {e}"))?;
        let writer: SharedWriter = Arc::new(Mutex::new(Some(writer)));
        let io = Arc::new(Mutex::new(TermIo {
            ring: RingBuf::new(),
            subscribers: Vec::new(),
            dsr: DsrScanner::default(),
        }));
        let term = Arc::new(Term {
            shell_pid,
            master: Mutex::new(Some(pair.master)),
            writer: writer.clone(),
            killer: Mutex::new(killer),
            io: io.clone(),
            status: Mutex::new(Status { alive: true, exit_code: None, meta }),
        });
        self.terms
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), term.clone());
        self.update_idle();

        {
            let id = id.clone();
            let log = self.log.clone();
            std::thread::spawn(move || reader_loop(reader, io, writer, &id, &log));
        }
        {
            // The waiter owns the child and blocks on wait(), which detects the
            // exit at once without polling. Kills go through the cloned killer.
            let host = self.clone();
            let id = id.clone();
            std::thread::spawn(move || {
                let code = child.wait().map(|s| s.exit_code()).unwrap_or(0);
                {
                    let mut st = term.status.lock().unwrap_or_else(|p| p.into_inner());
                    st.alive = false;
                    st.exit_code = Some(code);
                }
                host.log.log(&format!("exit id={id} pid={shell_pid} code={code}"));
                // A closed terminal is already gone from the map, and its UI
                // asked for that, so only report exits of listed terminals.
                if host.term(&id).is_some() {
                    host.broadcast(&FromHost::Exited { id, code });
                }
            });
        }
        self.log.log(&format!("spawn id={id} pid={shell_pid} program={program}"));
        Ok(shell_pid)
    }

    /// Ends a terminal's program and forgets the terminal.
    fn close(&self, id: &str) -> Result<(), String> {
        let term = self
            .terms
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id)
            .ok_or_else(|| "That terminal is no longer open.".to_string())?;
        self.update_idle();
        teardown(&term);
        self.log.log(&format!("close id={id}"));
        Ok(())
    }

    fn close_all(&self) {
        let all: Vec<(String, Arc<Term>)> = self
            .terms
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
            .collect();
        for (id, term) in all {
            teardown(&term);
            self.log.log(&format!("close id={id} (shutdown)"));
        }
    }

    fn list(&self) -> Vec<TermEntry> {
        let terms = self.terms.lock().unwrap_or_else(|p| p.into_inner());
        let mut out: Vec<TermEntry> = terms
            .iter()
            .map(|(id, t)| {
                let st = t.status.lock().unwrap_or_else(|p| p.into_inner());
                TermEntry {
                    id: id.clone(),
                    shell_pid: t.shell_pid,
                    alive: st.alive,
                    exit_code: st.exit_code,
                    meta: st.meta.clone(),
                }
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Writes keystrokes verbatim. ConPTY cooks input itself, so `\r` is never
    /// translated to `\r\n`; a doubled newline would run a command twice.
    fn write_input(&self, id: &str, data: &[u8]) {
        let Some(term) = self.term(id) else {
            return;
        };
        let mut slot = term.writer.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(w) = slot.as_mut() {
            let _ = w.write_all(data).and_then(|()| w.flush());
        }
    }

    fn resize(&self, id: &str, rows: u16, cols: u16) {
        let Some(term) = self.term(id) else {
            return;
        };
        let master = term.master.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(m) = master.as_ref() {
            let _ = m.resize(PtySize { rows: rows.max(1), cols: cols.max(1), pixel_width: 0, pixel_height: 0 });
        }
    }

    /// Adds `client` as a subscriber of `id`. The ring goes out first, and live
    /// output follows with no gap and no duplicate, because both happen under
    /// the `io` lock that the reader thread also takes.
    fn subscribe(&self, client: u64, outbox: &Outbox, req: u64, id: &str) -> Result<(), String> {
        let term = self
            .term(id)
            .ok_or_else(|| "That terminal is no longer open.".to_string())?;
        let mut io = term.io.lock().unwrap_or_else(|p| p.into_inner());
        let _ = outbox.send(proto::encode(&Frame::Output { id: id.to_string(), data: io.ring.snapshot() }));
        let _ = outbox.send(proto::encode_json(&FromHost::Subscribed { req, id: id.to_string() }));
        io.subscribers.retain(|(c, _)| *c != client);
        io.subscribers.push((client, outbox.clone()));
        // The subscriber's xterm.js answers cursor queries from here on. A
        // partial query carried from before must not be completed and answered
        // a second time.
        io.dsr.reset();
        Ok(())
    }

    fn unsubscribe(&self, client: u64, id: &str) {
        if let Some(term) = self.term(id) {
            term.io
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .subscribers
                .retain(|(c, _)| *c != client);
        }
    }

    fn set_meta(&self, id: &str, meta: serde_json::Value) {
        if let Some(term) = self.term(id) {
            term.status.lock().unwrap_or_else(|p| p.into_inner()).meta = meta;
        }
    }

    fn connect_client(&self, outbox: Outbox) -> u64 {
        let id = self.next_client.fetch_add(1, Ordering::Relaxed);
        self.clients.lock().unwrap_or_else(|p| p.into_inner()).insert(id, outbox);
        self.update_idle();
        id
    }

    /// Forgets a connection and all its subscriptions, so the host answers
    /// cursor queries again for every terminal it was watching.
    fn disconnect_client(&self, client: u64) {
        self.clients.lock().unwrap_or_else(|p| p.into_inner()).remove(&client);
        let terms: Vec<Arc<Term>> = self
            .terms
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect();
        for t in terms {
            t.io.lock()
                .unwrap_or_else(|p| p.into_inner())
                .subscribers
                .retain(|(c, _)| *c != client);
        }
        self.update_idle();
    }
}

/// Closes one terminal's pseudo-terminal and process. The order matters: the
/// writer first, so ConPTY can flush; then the master, which closes the
/// pseudoconsole, so the reader gets EOF and console clients are terminated;
/// then a kill for anything left over.
fn teardown(term: &Term) {
    drop(term.writer.lock().unwrap_or_else(|p| p.into_inner()).take());
    drop(term.master.lock().unwrap_or_else(|p| p.into_inner()).take());
    let _ = term.killer.lock().unwrap_or_else(|p| p.into_inner()).kill();
}

/// Pumps PTY output into the ring and to every subscriber until EOF. A failed
/// send means that connection is gone, so it is dropped from the list.
///
/// While nobody is subscribed, the reader stands in for xterm.js and answers
/// cursor-position queries itself (see `dsr`). Without that, a terminal nobody
/// is viewing, for example while the UI restarts, could block its shell.
fn reader_loop(
    mut reader: Box<dyn Read + Send>,
    io: Arc<Mutex<TermIo>>,
    writer: SharedWriter,
    id: &str,
    log: &Logger,
) {
    let mut buf = vec![0u8; 64 * 1024];
    let mut answered_once = false;
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let chunk = &buf[..n];
                let mut g = io.lock().unwrap_or_else(|p| p.into_inner());
                if g.subscribers.is_empty() {
                    let answered = answer_queries(&mut g.dsr, chunk, &writer);
                    if answered > 0 && !answered_once {
                        // First one only. A TUI that queries again would flood the log.
                        log.log(&format!("dsr-answer id={id}"));
                        answered_once = true;
                    }
                    // A query already answered must not reach the ring, or the
                    // next subscriber's xterm.js answers it again and the reply
                    // arrives in the shell as typed input.
                    let stored = if answered > 0 { dsr::strip_queries(chunk) } else { chunk.to_vec() };
                    g.ring.append(&stored);
                    continue;
                }
                g.ring.append(chunk);
                let frame = proto::encode(&Frame::Output { id: id.to_string(), data: chunk.to_vec() });
                g.subscribers.retain(|(_, tx)| tx.send(frame.clone()).is_ok());
            }
        }
    }
    log.log(&format!("reader-eof id={id}"));
}

/// Answers every cursor-position query in `chunk` with `dsr::DSR_ANSWER`, and
/// returns how many were answered. A closed terminal, whose writer is already
/// taken, answers nothing.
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

/// Serves the pipe until the host should exit. Returns an error only when the
/// first pipe instance cannot be created, which usually means another host
/// with the same build id is already running. Later instances are retried
/// instead (see `next_instance`).
pub async fn serve(host: Arc<Host>, pipe: String, idle_exit: Duration) -> std::io::Result<()> {
    let mut server = ServerOptions::new().first_pipe_instance(true).create(&pipe)?;
    host.log.log(&format!(
        "listening on {pipe} (protocol {}, build {}, pid {})",
        proto::PROTOCOL,
        proto::BUILD_ID,
        std::process::id()
    ));
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            res = server.connect() => {
                let connected = match res {
                    Ok(()) => {
                        let next = next_instance(&pipe, &host.log).await;
                        std::mem::replace(&mut server, next)
                    }
                    Err(e) => {
                        host.log.log(&format!("connect error: {e}"));
                        server = next_instance(&pipe, &host.log).await;
                        continue;
                    }
                };
                // Registered here, before this loop can look at the idle
                // timer again, so a host that has been idle can never exit
                // with a client that has just connected.
                let (tx, rx) = unbounded_channel::<Vec<u8>>();
                let client = host.connect_client(tx.clone());
                let host = host.clone();
                let stop_tx = stop_tx.clone();
                tokio::spawn(async move {
                    if serve_client(host, connected, client, tx, rx).await {
                        let _ = stop_tx.send(true);
                    }
                });
            }
            _ = stop_rx.changed() => {
                host.log.log("shutdown requested");
                return Ok(());
            }
            _ = tick.tick() => {
                if host.idle_for().is_some_and(|d| d >= idle_exit) {
                    host.log.log("idle: no terminals and no connections, exiting");
                    return Ok(());
                }
            }
        }
    }
}

/// A new instance of the host's pipe, for the next UI to connect to. A failure
/// here must not end the host, because that would end every shell it holds,
/// so it retries once a second until the pipe can be created again.
async fn next_instance(pipe: &str, log: &Logger) -> NamedPipeServer {
    let mut logged = false;
    loop {
        match ServerOptions::new().create(pipe) {
            Ok(server) => return server,
            Err(e) => {
                if !logged {
                    log.log(&format!("cannot create the next pipe instance ({e}); retrying every second"));
                    logged = true;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// Reads one frame from an async reader.
async fn read_frame<R: AsyncReadExt + Unpin>(r: &mut R) -> std::io::Result<Frame> {
    let mut header = [0u8; 5];
    r.read_exact(&mut header).await?;
    let (len, kind) = proto::parse_header(header)?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    proto::decode_body(kind, body)
}

/// Serves one connected UI, already registered as `client` with outbox `tx`,
/// until it disconnects. Returns true when it asked
/// the host to shut down.
async fn serve_client(
    host: Arc<Host>,
    pipe: NamedPipeServer,
    client: u64,
    tx: Outbox,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
) -> bool {
    let (mut rd, mut wr) = tokio::io::split(pipe);
    let writer = tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if wr.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    host.log.log(&format!("client {client} connected"));
    let mut shutdown = false;
    loop {
        let frame = match read_frame(&mut rd).await {
            Ok(f) => f,
            Err(_) => break,
        };
        match frame {
            Frame::Input { id, data } => host.write_input(&id, &data),
            Frame::Output { .. } => {}
            Frame::Json(body) => match serde_json::from_slice::<ToHost>(&body) {
                Ok(ToHost::Shutdown) => {
                    shutdown = true;
                    let h = host.clone();
                    let _ = tokio::task::spawn_blocking(move || h.close_all()).await;
                    break;
                }
                Ok(msg) => handle(&host, client, &tx, msg).await,
                Err(e) => {
                    let req = serde_json::from_slice::<serde_json::Value>(&body)
                        .ok()
                        .and_then(|v| v.get("req").and_then(|r| r.as_u64()))
                        .unwrap_or(0);
                    let _ = tx.send(proto::encode_json(&FromHost::Error {
                        req,
                        message: format!("Unrecognized request: {e}"),
                    }));
                }
            },
        }
    }
    host.disconnect_client(client);
    host.log.log(&format!("client {client} disconnected"));
    // Let the writer send what is queued, such as the last reply, then stop.
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(1), writer).await;
    shutdown
}

async fn handle(host: &Arc<Host>, client: u64, tx: &Outbox, msg: ToHost) {
    let reply = match msg {
        ToHost::Hello { req, protocol } => {
            host.log.log(&format!("client {client} hello protocol={protocol}"));
            Some(FromHost::HelloOk {
                req,
                protocol: proto::PROTOCOL,
                build: proto::BUILD_ID.to_string(),
                pid: std::process::id(),
            })
        }
        ToHost::Spawn { req, id, program, args, cwd, env, rows, cols, meta } => {
            let h = host.clone();
            let id2 = id.clone();
            let res = tokio::task::spawn_blocking(move || {
                h.spawn(id2, &program, &args, &cwd, &env, rows, cols, meta)
            })
            .await
            .unwrap_or_else(|e| Err(format!("Spawn failed: {e}")));
            Some(match res {
                Ok(shell_pid) => FromHost::Spawned { req, id, shell_pid },
                Err(message) => FromHost::Error { req, message },
            })
        }
        ToHost::List { req } => Some(FromHost::Listed { req, terminals: host.list() }),
        ToHost::Subscribe { req, id } => match host.subscribe(client, tx, req, &id) {
            // `subscribe` already queued the ring and `Subscribed`.
            Ok(()) => None,
            Err(message) => Some(FromHost::Error { req, message }),
        },
        ToHost::Unsubscribe { id } => {
            host.unsubscribe(client, &id);
            None
        }
        ToHost::Resize { id, rows, cols } => {
            host.resize(&id, rows, cols);
            None
        }
        ToHost::SetMeta { id, meta } => {
            host.set_meta(&id, meta);
            None
        }
        ToHost::Close { req, id } => {
            let h = host.clone();
            let id2 = id.clone();
            let res = tokio::task::spawn_blocking(move || h.close(&id2))
                .await
                .unwrap_or_else(|e| Err(format!("Close failed: {e}")));
            Some(match res {
                Ok(()) => FromHost::Closed { req, id },
                Err(message) => FromHost::Error { req, message },
            })
        }
        // Handled by the caller, which must stop reading after it.
        ToHost::Shutdown => None,
    };
    if let Some(reply) = reply {
        let _ = tx.send(proto::encode_json(&reply));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn an_empty_host_counts_as_idle_and_a_client_ends_that() {
        let host = Host::new(Logger::open(None));
        assert!(host.idle_for().is_some());
        let (tx, _rx) = unbounded_channel();
        let c = host.connect_client(tx);
        assert!(host.idle_for().is_none());
        host.disconnect_client(c);
        assert!(host.idle_for().is_some());
    }
}
