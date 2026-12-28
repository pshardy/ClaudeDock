// Jobs that a tool runs on a PC, such as tests or builds in a queue.
//
// A tool describes its jobs in a file on the PC where they run, in the folder
// `%LOCALAPPDATA%\ClaudeDock\jobs` (docs/job-files.md is the format). The dock on
// that PC reads the files and sends the jobs to the docks that are connected to
// it. The panel shows them in the PC's details.
//
// Each dock remembers for itself which failures its user cleared, and which ones
// it has told the user about (`memory`). It never writes to a tool's file.
//
// One thread does everything here: it looks at the folder every few seconds,
// and then decides which notifications are due (`alerts`).

mod alerts;
mod file;
mod memory;

use crate::logging;
use crate::remote::client::RemoteManager;
use memory::Memory;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime};

const LOOK_EVERY: Duration = Duration::from_millis(2500);

/// A failure older than this is not shown any more.
const FAILURE_SHOWN_MS: i64 = 24 * 3_600_000;

/// One job. Only jobs that wait or run, and failed ones, are listed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    /// The file's name without `.json`, a slash, and the job's id in the file.
    pub id: String,
    pub name: String,
    /// The state in the file, or `interrupted` for a running job whose tool is
    /// gone. A state that this dock doesn't know is shown as it is.
    pub state: String,
    /// Times in epoch ms.
    pub added: Option<i64>,
    pub started: Option<i64>,
    /// For an interrupted job, when the file was last written.
    pub ended: Option<i64>,
    /// Who asked for it, for display.
    pub by: Option<String>,
    /// The Claude session that asked for it. It can run on any PC.
    pub session_id: Option<String>,
    /// The graphics card it uses.
    pub card: Option<String>,
    /// It measures time, so other work on the PC would disturb it.
    pub timing: bool,
    pub reason: Option<String>,
}

impl Job {
    pub fn is_failed(&self) -> bool {
        matches!(self.state.as_str(), "failed" | "interrupted")
    }

    /// Moves every time by `offset` ms, from another PC's clock to this one's.
    pub fn shift_times(&mut self, offset: i64) {
        for t in [&mut self.added, &mut self.started, &mut self.ended].into_iter().flatten() {
            *t = t.saturating_add(offset);
        }
    }
}

/// The jobs of this PC.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Own {
    pub jobs: Vec<Job>,
    /// Whether a tool has a job file here, also while it has no jobs. The panel
    /// then always keeps room for the number of jobs.
    pub has_tool: bool,
}

/// Managed state.
pub struct Jobs {
    /// As the files have them, with the failures that the user cleared.
    own: Mutex<Own>,
    memory: Mutex<Memory>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The PC whose details a clicked notification asks for, until the panel takes
/// it. The click can start the dock, so it may come before the panel is ready.
static TO_OPEN: Mutex<Option<String>> = Mutex::new(None);

fn folder() -> Option<PathBuf> {
    // A debug build reads its own folder, so a test can't be mistaken for real
    // jobs.
    let root = if crate::devbuild::IS_DEBUG { "ClaudeDock-dev" } else { "ClaudeDock" };
    #[cfg(debug_assertions)]
    let sub = format!("jobs{}", crate::devbuild::instance());
    #[cfg(not(debug_assertions))]
    let sub = "jobs";
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(root).join(sub))
}

pub fn start<R: Runtime>(app: &AppHandle<R>) {
    let state = app.path().app_data_dir().ok().map(|d| d.join("jobs-state.json"));
    app.manage(Jobs { own: Mutex::default(), memory: Mutex::new(Memory::load(state)) });
    let app = app.clone();
    std::thread::spawn(move || {
        let mut reader = file::Reader::default();
        let mut alerts = alerts::Alerts::default();
        loop {
            let now = chrono::Utc::now().timestamp_millis();
            if let Some(dir) = folder() {
                let jobs = reader.read(&dir, now);
                set_own(&app, Own { jobs, has_tool: reader.has_files() });
            }
            notify(&app, &mut alerts, now);
            save(&app, now);
            std::thread::sleep(LOOK_EVERY);
        }
    });
}

/// Writes what `memory` holds, if it changed. Not under its lock, because the
/// connections to other PCs wait for that lock too.
fn save<R: Runtime>(app: &AppHandle<R>, now: i64) {
    static WRITING: Mutex<()> = Mutex::new(());
    let _writing = lock(&WRITING);
    let jobs = app.state::<Jobs>();
    let due = lock(&jobs.memory).take_unsaved(now);
    if let Some((path, bytes)) = due {
        if let Err(e) = memory::write(&path, &bytes) {
            logging::log(&format!("jobs: couldn't save {}: {e}", path.display()));
            lock(&jobs.memory).write_failed();
        }
    }
}

fn set_own<R: Runtime>(app: &AppHandle<R>, found: Own) {
    let jobs = app.state::<Jobs>();
    {
        let mut own = lock(&jobs.own);
        if *own == found {
            return;
        }
        *own = found;
        let mut memory = lock(&jobs.memory);
        own.jobs.iter().filter(|j| !j.is_failed()).for_each(|j| memory.forget("", &j.id));
    }
    let _ = app.emit("jobs-update", own_shown(app));
    crate::remote::server::jobs_changed(app);
}

/// This PC's jobs, for a dock on another PC. That dock has its own memory of
/// what its user cleared.
pub fn own<R: Runtime>(app: &AppHandle<R>) -> Own {
    app.try_state::<Jobs>().map(|j| lock(&j.own).clone()).unwrap_or_default()
}

/// This PC's jobs without the failures that the user cleared.
fn own_shown<R: Runtime>(app: &AppHandle<R>) -> Own {
    let mut own = own(app);
    hide_cleared(app, "", &mut own.jobs);
    own
}

/// Drops the failures of `pc` that the user cleared here.
pub fn hide_cleared<R: Runtime>(app: &AppHandle<R>, pc: &str, jobs: &mut Vec<Job>) {
    if let Some(state) = app.try_state::<Jobs>() {
        let memory = lock(&state.memory);
        jobs.retain(|j| !j.is_failed() || !memory.is_cleared(pc, &j.id));
    }
}

/// Raises the notifications about jobs on other PCs that are due.
fn notify<R: Runtime>(app: &AppHandle<R>, alerts: &mut alerts::Alerts, now: i64) {
    let Some(mgr) = app.try_state::<RemoteManager>() else { return };
    let pcs = mgr.list();
    let cfg = crate::settings::read(app);
    let muted = muted_sessions(app, &pcs);
    let gates = alerts::Gates {
        enabled: cfg.notifications_enabled,
        // Asked only while something is due, because it looks at every process.
        streaming: cfg.silence_while_streaming && alerts.pending() && crate::win::is_steam_streaming(),
        muted: &|id| muted.iter().any(|m| m == id),
    };
    let due = alerts.pass(&pcs, &mut lock(&app.state::<Jobs>().memory), &gates, now);
    for alert in due {
        let link = format!("claudedock://pc/{}", alert.pc);
        match crate::notify::toast_link(app, &link, &alert.title, &alert.body) {
            Ok(()) => logging::log(&format!("NOTIFY jobs of pc={}", alert.pc)),
            Err(e) => logging::log(&format!("NOTIFY failed for jobs of pc={}: {e}", alert.pc)),
        }
    }
}

/// The ids of all muted sessions, here and on the other PCs.
fn muted_sessions<R: Runtime>(app: &AppHandle<R>, pcs: &[crate::remote::client::PcView]) -> Vec<String> {
    let mut out: Vec<String> = pcs
        .iter()
        .flat_map(|p| p.sessions.iter().filter(|s| s.session.muted).map(|s| s.session.id.clone()))
        .collect();
    if let Some(reg) = app.try_state::<crate::state::SessionRegistry>() {
        out.extend(crate::state::read_registry(&reg).iter().filter(|s| s.muted).map(|s| s.session_id.clone()));
    }
    out
}

/// A click on a notification asks for a PC's details.
pub fn open_details<R: Runtime>(app: &AppHandle<R>, pc: String) {
    *lock(&TO_OPEN) = Some(pc);
    let _ = app.emit_to("main", "pc-open", ());
}

/// Takes the PC whose details a notification asked for.
#[tauri::command]
pub fn pc_to_open() -> Option<String> {
    lock(&TO_OPEN).take()
}

/// This PC's jobs, as `jobs-update` sends them.
#[tauri::command]
pub fn job_list(app: AppHandle) -> Own {
    own_shown(&app)
}

/// Removes failed jobs from the panel. An empty `pc` means this PC. The jobs' own
/// file stays as it is.
#[tauri::command(async)]
pub fn job_clear(app: AppHandle, pc: String, ids: Vec<String>) {
    let now = chrono::Utc::now().timestamp_millis();
    let jobs = if pc.is_empty() { own(&app).jobs } else { app.state::<RemoteManager>().jobs(&pc) };
    {
        let state = app.state::<Jobs>();
        let mut memory = lock(&state.memory);
        for job in jobs.iter().filter(|j| j.is_failed() && ids.contains(&j.id)) {
            memory.clear(&pc, &job.id, now);
        }
    }
    if pc.is_empty() {
        let _ = app.emit("jobs-update", own_shown(&app));
    } else {
        app.state::<RemoteManager>().jobs_cleared(&app, &pc);
    }
    // At once, because the user may quit the dock right after it.
    save(&app, now);
}
