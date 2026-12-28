// Answers docks on other PCs. See the parent module for the whole picture.
//
// Each connected dock is a `Peer` with a reader and a writer task. The writer
// takes everything from the peer's `OutQueue`, so no caller here waits for the
// network. A peer that sends nothing for `DEAD_AFTER` is dropped, and with it
// everything it was watching. Its terminals keep running.

use super::proto::{
    self, Action, Opened, Outcome, RemoteSession, Report, Request, DEAD_AFTER, MAX_REQUEST, PING_EVERY, PROTOCOL,
};
use super::queue::{Next, OutQueue};
use crate::logging;
use crate::media::MediaItem;
use crate::ptyhost::fanout::{Viewer, ViewerId};
use crate::ptyhost::proto::Frame;
use crate::state::SessionRegistry;
use crate::term::{ShellPids, Startup, TermManager};
use crate::watcher::{WatcherMsg, WatcherTx};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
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
    /// The terminal that the user is looking at over there, and the one that is
    /// on screen there.
    looking: Mutex<(Option<String>, Option<String>)>,
    /// When the user last did something here from over there, in epoch ms.
    last_used: AtomicI64,
    /// The notifications that it has not confirmed yet: session, needs-you.
    unconfirmed: Mutex<Vec<(String, bool)>>,
    /// An image that is on its way from there.
    image: Mutex<super::image::Incoming>,
    /// Ends the connection, also while a write to it is stuck.
    cut: tokio::sync::Notify,
    /// The sessions as sent last, so an unchanged list is not sent again.
    sent: Mutex<Option<Vec<RemoteSession>>>,
}

impl Peer {
    fn watching(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.watching.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn looking(&self) -> std::sync::MutexGuard<'_, (Option<String>, Option<String>)> {
        self.looking.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn unconfirmed(&self) -> std::sync::MutexGuard<'_, Vec<(String, bool)>> {
        self.unconfirmed.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn mark_used(&self) {
        self.last_used.store(chrono::Utc::now().timestamp_millis(), Ordering::Relaxed);
    }
}

/// Managed state. It has no peers while the user doesn't allow other docks.
#[derive(Default)]
pub struct RemoteServer {
    peers: Mutex<Vec<Arc<Peer>>>,
    /// The task that waits for connections, while they are allowed.
    listener: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
    /// Whether other docks may connect. Changed and read while `peers` is
    /// locked, so no connection slips in after the user turned it off.
    allowed: AtomicBool,
    /// The watcher has listed the sessions at least once. Until then an empty
    /// list means nothing, and it is not sent.
    sessions_known: AtomicBool,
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

/// Starts or stops answering other docks. Stopping also ends the connections
/// that are open. The terminals keep running.
pub fn allow<R: Runtime>(app: &AppHandle<R>, allowed: bool) {
    let server = app.state::<RemoteServer>();
    let mut listener = server.listener.lock().unwrap_or_else(|p| p.into_inner());
    if allowed && listener.is_none() {
        let app = app.clone();
        *listener = Some(tauri::async_runtime::spawn(async move { listen(app).await }));
    } else if !allowed {
        if let Some(task) = listener.take() {
            task.abort();
            logging::log("REMOTE stopped serving other docks");
        }
    }
    let peers = server.peers();
    server.allowed.store(allowed, Ordering::Relaxed);
    if !allowed {
        for peer in peers.iter() {
            peer.cut.notify_one();
        }
    }
}

/// Whether some connected dock fits `test`.
fn any_peer<R: Runtime>(app: &AppHandle<R>, test: impl Fn(&Peer) -> bool) -> bool {
    app.try_state::<RemoteServer>().is_some_and(|s| s.peers().iter().any(|p| test(p)))
}

/// Whether a dock on another PC is connected, which then does the notifying.
pub fn is_watched<R: Runtime>(app: &AppHandle<R>) -> bool {
    any_peer(app, |_| true)
}

/// Whether a user on another PC is looking at terminal `id` right now.
pub fn is_looked_at<R: Runtime>(app: &AppHandle<R>, id: &str) -> bool {
    any_peer(app, |p| p.looking().0.as_deref() == Some(id))
}

/// Whether terminal `id` is on screen on another PC.
pub fn is_shown_elsewhere<R: Runtime>(app: &AppHandle<R>, id: &str) -> bool {
    any_peer(app, |p| p.looking().1.as_deref() == Some(id))
}

/// Lets another dock tell the user about a session. With several connected, it
/// is the one that the user worked with last. Returns false if none is
/// connected any more, and then this PC has to notify.
pub fn hand_over<R: Runtime>(app: &AppHandle<R>, session: &str, needs_you: bool) -> bool {
    let Some(server) = app.try_state::<RemoteServer>() else {
        return false;
    };
    let peers = server.peers();
    let Some(peer) = peers.iter().max_by_key(|p| p.last_used.load(Ordering::Relaxed)) else {
        return false;
    };
    peer.unconfirmed().push((session.to_string(), needs_you));
    peer.queue.message(&Report::Attention { session: session.to_string(), needs_you });
    true
}

/// Whether the watcher has listed this PC's sessions since the dock started.
pub fn sessions_known<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.try_state::<RemoteServer>().is_some_and(|s| s.sessions_known.load(Ordering::Relaxed))
}

/// The watcher calls this after each change of its sessions.
pub fn sessions_changed<R: Runtime>(app: &AppHandle<R>) {
    if let Some(server) = app.try_state::<RemoteServer>() {
        server.sessions_known.store(true, Ordering::Relaxed);
        send_sessions(app);
    }
}

/// Sends the present list of sessions to every connected dock that doesn't have
/// it yet.
fn send_sessions<R: Runtime>(app: &AppHandle<R>) {
    let (Some(server), Some(registry)) = (app.try_state::<RemoteServer>(), app.try_state::<SessionRegistry>()) else {
        return;
    };
    // Held over the whole call, for the same reason as in `terminals_changed`.
    let peers = server.peers();
    if peers.is_empty() || !server.sessions_known.load(Ordering::Relaxed) {
        return;
    }
    let mut sessions: Vec<RemoteSession> =
        crate::state::read_registry(&registry).iter().map(RemoteSession::from).collect();
    // The watcher keeps them in a map, whose order changes by itself.
    sessions.sort_by(|a, b| a.id.cmp(&b.id));
    for peer in peers.iter() {
        let mut sent = peer.sent.lock().unwrap_or_else(|p| p.into_inner());
        if sent.as_ref() != Some(&sessions) {
            peer.queue.sessions(&Report::Sessions {
                now: chrono::Utc::now().timestamp_millis(),
                sessions: sessions.clone(),
            });
            *sent = Some(sessions.clone());
        }
    }
}

/// Sends new images of a terminal's session to the docks that have it open.
/// `media` calls it.
pub fn media_changed<R: Runtime>(app: &AppHandle<R>, terminal: &str, session: &str, items: &[MediaItem], reset: bool) {
    if let Some(server) = app.try_state::<RemoteServer>() {
        for peer in server.peers().iter().filter(|p| p.watching().contains(terminal)) {
            send_media(peer, terminal, session, items, reset);
        }
    }
}

fn send_media(peer: &Peer, terminal: &str, session: &str, items: &[MediaItem], reset: bool) {
    // The newest ones, if there are too many.
    let items = &items[items.len().saturating_sub(super::media::MAX_ITEMS)..];
    // The other PC asks for a file by the item's public id, so it needs no path.
    let items = items.iter().map(|i| MediaItem { id: super::media::public_id(&i.id), path: String::new(), ..i.clone() }).collect();
    peer.queue.message(&Report::Media { terminal: terminal.to_string(), session_id: session.to_string(), items, reset });
}

/// Sends this PC's jobs to every connected dock. `jobs` calls it after each
/// change.
pub fn jobs_changed<R: Runtime>(app: &AppHandle<R>) {
    if let Some(server) = app.try_state::<RemoteServer>() {
        // Held over the whole loop, for the same reason as in `terminals_changed`.
        for peer in server.peers().iter() {
            let own = crate::jobs::own(app);
            let now = chrono::Utc::now().timestamp_millis();
            peer.queue.jobs(&Report::Jobs { now, jobs: own.jobs, has_tool: Some(own.has_tool) });
        }
    }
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
    let create = |first: bool| ServerOptions::new().first_pipe_instance(first).create(&name);
    // Connections from before the user turned this off and on again can take a
    // moment to close, and until then the name is taken. `allow` ends this task
    // when the user turns it off.
    let mut tries = 0;
    let mut server = loop {
        match create(true) {
            Ok(s) => break s,
            Err(e) => {
                tries += 1;
                if tries == 20 {
                    logging::log(&format!("REMOTE cannot serve {name} yet: {e}"));
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    };
    logging::log(&format!("REMOTE serving other docks on {name}"));
    loop {
        let connected = server.connect().await;
        let next = loop {
            match create(false) {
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
        looking: Mutex::default(),
        // The dock that connected last counts as used last, until one is used.
        last_used: AtomicI64::new(chrono::Utc::now().timestamp_millis()),
        unconfirmed: Mutex::default(),
        image: Mutex::default(),
        cut: tokio::sync::Notify::new(),
        sent: Mutex::default(),
    });
    peer.queue.message(&Report::Hello { protocol: PROTOCOL, name: pc_name(), features: proto::features() });
    logging::log(&format!("REMOTE dock {} connected, protocol {protocol}", peer.id));

    if !peer.accepted {
        // It reads the version from the greeting and tells its user. It isn't in
        // `peers`, so it must not stay after access is turned off.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), write_reports(&app, &peer, wr)).await;
        return;
    }
    {
        let server = app.state::<RemoteServer>();
        let mut peers = server.peers();
        if !server.allowed.load(Ordering::Relaxed) {
            return;
        }
        peers.push(peer.clone());
    }
    terminals_changed(&app);
    send_sessions(&app);
    jobs_changed(&app);
    tokio::select! {
        () = peer.cut.notified() => {}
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
    // What the user was never told over there is told now, by another dock or by
    // this PC.
    let missed = std::mem::take(&mut *peer.unconfirmed());
    for (session, needs_you) in missed {
        crate::notify::dispatcher::on_missed(&app, &session, needs_you);
    }
}

/// Carries out the peer's requests until it goes away or falls silent.
async fn read_requests<R: Runtime>(app: &AppHandle<R>, peer: &Arc<Peer>, rd: &mut ReadHalf<NamedPipeServer>) {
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
                    peer.mark_used();
                    let _ = app.state::<TermManager>().write_bytes(&id, &data);
                }
            }
            Ok(Ok(Frame::Output { .. })) => {}
            Ok(Err(_)) | Err(_) => return,
        }
    }
}

fn carry_out<R: Runtime>(app: &AppHandle<R>, peer: &Arc<Peer>, request: Request) {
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
            // Over both steps, so that an image that `media_changed` sends in
            // between can't be followed by an older list.
            let server = app.state::<RemoteServer>();
            let _peers = server.peers();
            if let Some(media) = app.try_state::<crate::media::MediaState>().map(|m| m.get(&id)) {
                if let Some(session) = &media.session_id {
                    send_media(peer, &id, session, &media.items, true);
                }
            }
        }
        Request::Looking { looked_at, shown } => {
            if looked_at.is_some() {
                peer.mark_used();
            }
            *peer.looking() = (looked_at, shown.clone());
            if let Some(id) = shown {
                leave_plans_to_terminal(app, &id);
            }
        }
        Request::Noticed { session } => peer.unconfirmed().retain(|(s, _)| *s != session),
        Request::Do { n, action } => {
            // Opening and closing a terminal wait for the PTY host.
            let (app, peer) = (app.clone(), peer.clone());
            tauri::async_runtime::spawn_blocking(move || {
                let is_part = matches!(action, Action::Media { .. });
                let outcome = act(&app, &peer, action).unwrap_or_else(|e| Outcome { error: Some(e), ..Default::default() });
                let did = Report::Did { n, outcome };
                if !is_part {
                    peer.queue.message(&did);
                } else if !peer.queue.part(&did) {
                    let error = Some("Too many images were asked for at once.".to_string());
                    peer.queue.message(&Report::Did { n, outcome: Outcome { error, ..Default::default() } });
                }
            });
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

/// Does what the user of another PC asks for. The error is shown to them.
fn act<R: Runtime>(app: &AppHandle<R>, peer: &Peer, action: Action) -> Result<Outcome, String> {
    let mgr = app.state::<TermManager>();
    let pids = app.state::<ShellPids>();
    let tell = |msg: WatcherMsg| {
        app.try_state::<WatcherTx>()
            .and_then(|tx| tx.send(msg).ok())
            .ok_or_else(|| "The dock there is still starting, or closing.".to_string())
    };
    let mut outcome = Outcome::default();
    match action {
        Action::Open { cwd, resume } => {
            let startup = if resume.is_some() || crate::settings::read(app).auto_run_claude {
                Startup::Claude { resume: resume.as_deref() }
            } else {
                Startup::Shell
            };
            // Not selected, so no window opens in front of a user at this PC.
            outcome.terminal = Some(mgr.create(app, &pids, &cwd, startup, None, false)?.id);
        }
        Action::Close { terminal } => mgr.close(app, &pids, &terminal)?,
        Action::Rename { session, terminal, name } => {
            let name = name.trim().to_string();
            if let Some(session_id) = session {
                let custom_name = (!name.is_empty()).then(|| name.clone());
                tell(WatcherMsg::SetName { session_id, custom_name })?;
            }
            if let Some(terminal) = terminal {
                mgr.rename(app, &terminal, &name)?;
            }
        }
        Action::Mute { sessions, muted } => tell(WatcherMsg::SetMuted { session_ids: sessions, muted })?,
        Action::Dismiss { session } => tell(WatcherMsg::DismissEnded { session_id: Some(session) })?,
        Action::Folders => outcome.folders = crate::projects::recent(app),
        Action::Load => outcome.load = Some(crate::load::read()),
        Action::Image { first, part, last } => {
            let image = peer.image.lock().unwrap_or_else(|p| p.into_inner()).take(first, &part, last)?;
            outcome.path = image.map(|png| super::image::save(&png)).transpose()?;
        }
        Action::Media { terminal, item, offset } => {
            outcome.media = Some(super::media::read_part(app, &terminal, &item, offset)?);
        }
        Action::Control { request } => outcome.reply = Some(crate::ipc::control::answer_other_pc(app, request)),
    }
    Ok(outcome)
}

/// Takes the plan window of this terminal's session down, so that the plan is
/// asked in the terminal, where the user on the other PC can see it.
fn leave_plans_to_terminal<R: Runtime>(app: &AppHandle<R>, terminal: &str) {
    let (Some(registry), Some(plans)) =
        (app.try_state::<SessionRegistry>(), app.try_state::<crate::plan::PlanManager>())
    else {
        return;
    };
    let sessions: Vec<String> = crate::state::read_registry(&registry)
        .iter()
        .filter(|s| s.dock_terminal_id.as_deref() == Some(terminal))
        .map(|s| s.session_id.clone())
        .collect();
    for session in sessions {
        plans.clear_session(app, &session);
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

/// This PC's name, as other docks get it.
pub fn pc_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".to_string())
}
