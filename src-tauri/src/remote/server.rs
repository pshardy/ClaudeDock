// Answers docks on other PCs. See the parent module for the whole picture.
//
// Each connected dock is a `Peer` with a reader and a writer task. The writer
// takes everything from the peer's `OutQueue`, so no caller here waits for the
// network. A peer that sends nothing for `DEAD_AFTER` is dropped, and with it
// everything it was watching. Its terminals keep running.

use super::proto::{self, Opened, Report, Request, DEAD_AFTER, MAX_REQUEST, PING_EVERY, PROTOCOL};
use super::queue::{Next, OutQueue};
use crate::logging;
use crate::ptyhost::fanout::{Viewer, ViewerId};
use crate::ptyhost::proto::Frame;
use crate::term::TermManager;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, Runtime};
use tokio::io::{AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

/// The pipe that the bridge connects to. It is separate from the dock's other
/// pipe, which also takes hook events. Only the same user and administrators
/// may write to it, by Windows' default for pipes. src/bin/claude-dock-remote.rs
/// repeats the name.
pub fn pipe_name() -> String {
    #[cfg(debug_assertions)]
    {
        format!(r"\\.\pipe\claude-dock-dev-remote{}", crate::devbuild::instance())
    }
    #[cfg(not(debug_assertions))]
    {
        r"\\.\pipe\claude-dock-remote".to_string()
    }
}

/// One connected dock.
struct Peer {
    id: u64,
    queue: Arc<OutQueue>,
    /// Whether it speaks this dock's protocol. If not, it only gets the
    /// greeting, so it can say why it does not connect, and closes.
    accepted: bool,
    /// The terminals it watches.
    watching: Mutex<HashSet<String>>,
}

impl Peer {
    fn watching(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.watching.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Managed state while the server runs.
#[derive(Default)]
pub struct RemoteServer {
    peers: Mutex<Vec<Arc<Peer>>>,
}

impl RemoteServer {
    fn peers(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Peer>>> {
        self.peers.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Puts a terminal's output into a peer's queue.
struct QueueViewer {
    queue: Arc<OutQueue>,
    id: String,
}

impl Viewer for QueueViewer {
    fn replay(&self, ring: Vec<u8>) -> bool {
        self.queue.replay(&self.id, ring)
    }

    fn output(&self, data: &[u8]) -> bool {
        self.queue.output(&self.id, data)
    }
}

/// Starts answering other docks, if the user allows it.
pub fn start<R: Runtime>(app: &AppHandle<R>) {
    if !crate::settings::read(app).remote_access {
        return;
    }
    app.manage(RemoteServer::default());
    let app = app.clone();
    tauri::async_runtime::spawn(async move { listen(app).await });
}

/// Sends every connected dock the present list of terminals. Does nothing
/// while no other dock is connected. `TermManager` calls it after each change,
/// without holding its lock.
pub fn terminals_changed<R: Runtime>(app: &AppHandle<R>) {
    let (Some(server), Some(mgr)) = (app.try_state::<RemoteServer>(), app.try_state::<TermManager>()) else {
        return;
    };
    // Held over the whole loop, so two changes at once can't leave a peer with
    // the older list.
    for peer in server.peers().iter() {
        let terminals = mgr.remote_list(peer.id);
        peer.watching().retain(|id| {
            let open = terminals.iter().any(|t| t.id == *id);
            if !open {
                peer.queue.forget(id);
            }
            open
        });
        peer.queue.terminals(&Report::Terminals { terminals });
    }
}

async fn listen<R: Runtime>(app: AppHandle<R>) {
    let name = pipe_name();
    let mut first = true;
    let mut create = || {
        let made = ServerOptions::new().first_pipe_instance(first).create(&name);
        first = false;
        made
    };
    let mut server = match create() {
        Ok(s) => s,
        Err(e) => {
            logging::log(&format!("REMOTE cannot serve {name}: {e}"));
            return;
        }
    };
    logging::log(&format!("REMOTE serving other docks on {name}"));
    loop {
        let connected = server.connect().await;
        let next = loop {
            match create() {
                Ok(s) => break s,
                Err(e) => {
                    logging::log(&format!("REMOTE cannot create the next pipe instance: {e}"));
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        };
        let pipe = std::mem::replace(&mut server, next);
        if connected.is_ok() {
            let app = app.clone();
            tauri::async_runtime::spawn(async move { serve(app, pipe).await });
        }
    }
}

async fn serve<R: Runtime>(app: AppHandle<R>, pipe: NamedPipeServer) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let (mut rd, wr) = tokio::io::split(pipe);

    let hello = tokio::time::timeout(DEAD_AFTER, proto::read_frame(&mut rd, MAX_REQUEST)).await;
    let Ok(Ok(Frame::Json(body))) = hello else {
        return;
    };
    let Ok(Request::Hello { protocol, .. }) = serde_json::from_slice(&body) else {
        return;
    };
    let peer = Arc::new(Peer {
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        queue: Arc::default(),
        accepted: protocol == PROTOCOL,
        watching: Mutex::default(),
    });
    peer.queue.message(&Report::Hello { protocol: PROTOCOL, name: pc_name(), features: Vec::new() });
    logging::log(&format!("REMOTE dock {} connected, protocol {protocol}", peer.id));

    if peer.accepted {
        app.state::<RemoteServer>().peers().push(peer.clone());
        terminals_changed(&app);
    }
    tokio::select! {
        () = read_requests(&app, &peer, &mut rd) => {}
        () = write_reports(&app, &peer, wr) => {}
    }

    app.state::<RemoteServer>().peers().retain(|p| p.id != peer.id);
    peer.queue.close();
    let watched: Vec<String> = peer.watching().drain().collect();
    let mgr = app.state::<TermManager>();
    for id in watched {
        mgr.detach_remote(&app, &id, peer.id);
    }
    logging::log(&format!("REMOTE dock {} disconnected", peer.id));
}

/// Carries out the peer's requests until it goes away or falls silent.
async fn read_requests<R: Runtime>(app: &AppHandle<R>, peer: &Peer, rd: &mut ReadHalf<NamedPipeServer>) {
    loop {
        match tokio::time::timeout(DEAD_AFTER, proto::read_frame(rd, MAX_REQUEST)).await {
            Ok(Ok(Frame::Json(body))) => {
                // A request from a newer dock that this one does not know is
                // ignored. That dock checks `features` first.
                if let (true, Ok(request)) = (peer.accepted, serde_json::from_slice(&body)) {
                    carry_out(app, peer, request);
                }
            }
            Ok(Ok(Frame::Input { id, data })) => {
                // Only into a terminal that the user has open over there.
                if peer.watching().contains(&id) {
                    let _ = app.state::<TermManager>().write_bytes(&id, &data);
                }
            }
            Ok(Ok(Frame::Output { .. })) => {}
            Ok(Err(_)) | Err(_) => return,
        }
    }
}

fn carry_out<R: Runtime>(app: &AppHandle<R>, peer: &Peer, request: Request) {
    let mgr = app.state::<TermManager>();
    let viewer = ViewerId::Remote(peer.id);
    match request {
        Request::Hello { .. } | Request::Ping => {}
        Request::Attach { id, rows, cols, reason } => {
            // First, so a connection that ends now is cleaned up completely.
            peer.watching().insert(id.clone());
            let _ = mgr.resize(app, &id, viewer, (rows, cols));
            let _ = match reason {
                Opened::ByUser => mgr.mark_used(app, &id, viewer),
                Opened::AgainAsOwner => mgr.reclaim_size(app, &id, viewer),
                Opened::Again => Ok(()),
            };
            attach(&mgr, peer, &id);
        }
        Request::Detach { id } => {
            peer.watching().remove(&id);
            mgr.detach_remote(app, &id, peer.id);
            peer.queue.forget(&id);
        }
        // A terminal that is gone needs no answer: the next list lacks it.
        Request::Resize { id, .. } | Request::Used { id } if !peer.watching().contains(&id) => {}
        Request::Resize { id, rows, cols } => {
            let _ = mgr.resize(app, &id, viewer, (rows, cols));
        }
        Request::Used { id } => {
            let _ = mgr.mark_used(app, &id, viewer);
        }
    }
}

fn attach(mgr: &TermManager, peer: &Peer, id: &str) {
    let viewer = QueueViewer { queue: peer.queue.clone(), id: id.to_string() };
    if mgr.attach_remote(id, peer.id, Box::new(viewer)).is_err() {
        peer.watching().remove(id);
    }
}

/// Sends what is queued, and a `Ping` from time to time.
async fn write_reports<R: Runtime>(app: &AppHandle<R>, peer: &Peer, mut wr: WriteHalf<NamedPipeServer>) {
    // The first one comes after a pause, so the greeting always goes first.
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    loop {
        let next = tokio::select! {
            next = peer.queue.next() => next,
            _ = ping.tick() => Some(Next::Send(proto::encode(&Report::Ping))),
        };
        match next {
            None => return,
            Some(Next::Send(bytes)) => {
                if wr.write_all(&bytes).await.is_err() {
                    return;
                }
            }
            Some(Next::Resync(id)) => {
                if peer.watching().contains(&id) {
                    logging::log(&format!("REMOTE dock {} fell behind on {id}, replaying", peer.id));
                    attach(&app.state::<TermManager>(), peer, &id);
                }
            }
        }
    }
}

fn pc_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".to_string())
}
