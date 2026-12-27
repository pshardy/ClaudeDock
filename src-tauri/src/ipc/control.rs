// Control API: requests from scripts and Claude sessions to open and close dock
// terminals, carried on the same named pipe as hook events.
//
// docs/terminal-api.md is the contract for this module. The request fields,
// reply shape, error codes and command-line rules below must match it, and so
// must the CLI client in src/bin/claude-dock-ctl.rs, which builds the same JSON
// by hand. Change all three together. `API_VERSION` is the number a client
// sees in every reply.
//
// A request is one JSON object on one line with an `op` key. Every request gets
// exactly one reply line on the same connection, success or failure, so a
// client can always read one line per request it wrote. The terminal id in a
// `term_open` reply is the handle the caller passes back to `term_close`.
//
// A request with `pc` is for another PC. The dock here sends it to the dock
// there (`remote::client`), which carries it out with the same code
// (`answer_other_pc`), and the reply travels back.
//
// Opening a terminal here does exactly what the panel's "new terminal" does
// (`TermManager::create`), except that the caller's line is typed into the
// shell instead of `claude`.

use crate::logging;
use crate::remote::client::{AskError, PcView, RemoteManager, Status};
use crate::remote::proto::{Action, RemoteSession};
use crate::term::{self, ShellPids, Startup, TermManager, ToolInputError, ToolStart, ToolStartError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager, Runtime};

/// Version of the control protocol, sent in every reply. Bump it only on a
/// change that breaks an existing client; added optional fields do not count.
pub const API_VERSION: u32 = 1;

/// Request fields that were added later. An older dock ignores a field that it
/// doesn't know, and would open a terminal here that was meant for another PC.
/// So a client that uses one of these first checks that `app_info` lists it.
pub const FEATURES: [&str; 3] = ["pc", "env", "request_key"];

/// The longest `request_key`, in characters.
const MAX_KEY: usize = 200;

/// The most keys in one `term_type`. They are sent with pauses, which together
/// must stay well below the time that a client waits for the reply.
const MAX_KEYS: usize = 20;

/// The largest request that is passed on to another PC, in bytes. It leaves
/// room below `remote::proto::MAX_REQUEST`, which would end the connection.
const MAX_PASSED_ON: usize = 512 * 1024;

/// The operations a client can ask for. Unknown fields are ignored, so a newer
/// client's extra fields degrade instead of failing.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Op {
    /// Open a dock terminal in `cwd`. At most one of `command` (one shell line,
    /// typed verbatim) and `argv` (a program and its arguments, quoted for
    /// PowerShell here) may be given; with neither, the shell opens with
    /// nothing typed. `focus` defaults to true, which selects the new terminal
    /// like a panel gesture does.
    TermOpen {
        cwd: String,
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        argv: Option<Vec<String>>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        focus: Option<bool>,
        /// Environment variables for the shell, by name. Read by `read_env`,
        /// because serde's errors quote the value, which can be a secret.
        #[serde(default)]
        env: Value,
        /// The caller's own name for this request. A repeat with the same key
        /// gets the terminal of the first one.
        #[serde(default)]
        request_key: Option<String>,
    },
    /// Type into a terminal that `term_open` opened: the text first, then the
    /// keys in their order.
    TermType {
        id: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        keys: Vec<Key>,
    },
    /// List the Claude sessions of this PC, or of `pc`.
    SessionList,
    /// List the other PCs that are set up in this dock.
    PcList,
    /// Close the dock terminal whose id `term_open` returned.
    TermClose { id: String },
    /// Describe the running dock. scripts/upgrade-release.ps1 uses this to
    /// find out whether the dock can hand over to a new build without closing
    /// its terminals. A dock built before this op existed answers
    /// `invalid_request`, which tells the script it cannot.
    AppInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Key {
    Enter,
    Escape,
    Tab,
    Up,
    Down,
    Left,
    Right,
}

impl Key {
    /// What a terminal sends for the key.
    fn sequence(self) -> &'static str {
        match self {
            Key::Enter => "\r",
            Key::Escape => "\x1b",
            Key::Tab => "\t",
            Key::Up => "\x1b[A",
            Key::Down => "\x1b[B",
            Key::Right => "\x1b[C",
            Key::Left => "\x1b[D",
        }
    }
}

/// Why a request failed. Serialized as the `error.code` string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The request itself is wrong: bad JSON shape, an unknown op, a bad
    /// command, or a `cwd` that is not an existing folder.
    InvalidRequest,
    /// The request named a terminal that is not open, because the user closed
    /// it or an earlier request did. Also for a `request_key` whose terminal has
    /// been closed.
    NotFound,
    /// `term_type` named a terminal that the user opened.
    NotAllowed,
    /// The request was valid but the pseudo-terminal or shell failed to start.
    SpawnFailed,
    /// The other PC isn't connected. Nothing was done there.
    Unreachable,
    /// The other PC got the request, but its answer didn't arrive. It may have
    /// been done.
    NoAnswer,
    /// The dock on the other PC is too old for the request, or it answered with
    /// an error code that this dock doesn't know.
    Unsupported,
}

#[derive(Debug, Serialize)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
}

/// The part of `TermInfo` a client needs. `id` is the handle.
#[derive(Debug, Serialize)]
pub struct TerminalRef {
    pub id: String,
    pub cwd: String,
    pub title: String,
    pub shell_pid: u32,
    /// An earlier request with the same `request_key` opened it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub existing: bool,
}

/// One Claude session, as `session_list` reports it. Times are epoch ms on the
/// clock of the PC that answers the client.
#[derive(Debug, PartialEq, Serialize)]
pub struct SessionRef {
    pub id: String,
    /// The handle of the dock terminal it runs in.
    pub terminal_id: Option<String>,
    pub name: Option<String>,
    pub cwd: String,
    /// `working`, `needs_answer`, `idle`, `ended` or `unknown`.
    pub state: &'static str,
    pub state_since: Option<i64>,
    /// What Claude waits for, while the state is `needs_answer`.
    pub waiting_for: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    /// What the session runs in, such as `Dock` or `CLI`.
    pub host: String,
}

impl From<&RemoteSession> for SessionRef {
    fn from(s: &RemoteSession) -> Self {
        let state = match s.activity.as_str() {
            _ if s.ended_at.is_some() => "ended",
            "busy" | "background" => "working",
            "waiting" => "needs_answer",
            "idle" | "unseen" => "idle",
            _ => "unknown",
        };
        SessionRef {
            id: s.id.clone(),
            terminal_id: s.terminal.clone(),
            name: s.custom_name.clone().or_else(|| s.ai_title.clone()).or_else(|| s.name.clone()),
            cwd: s.cwd.clone(),
            state,
            state_since: s.activity_since,
            waiting_for: s.waiting_message.clone().filter(|_| state == "needs_answer"),
            started_at: s.started_at,
            ended_at: s.ended_at,
            host: s.host.clone(),
        }
    }
}

/// Another PC that is set up in this dock.
#[derive(Debug, PartialEq, Serialize)]
pub struct PcRef {
    /// What a request gives as `pc`.
    pub id: String,
    pub name: String,
    pub reachable: bool,
    /// When the PC last sent anything, in epoch ms. Null before the first time.
    pub last_contact: Option<i64>,
}

impl From<&PcView> for PcRef {
    fn from(pc: &PcView) -> Self {
        PcRef {
            id: pc.id.clone(),
            name: pc.name.clone(),
            reachable: pc.status == Status::Connected,
            last_contact: pc.last_contact,
        }
    }
}

/// What `app_info` reports about the running dock.
#[derive(Debug, Serialize)]
pub struct AppInfo {
    pub pid: u32,
    /// Full path of the running `claudedock.exe`.
    pub exe: String,
    /// Whether this is a debug build.
    pub debug: bool,
    /// The build id of the PTY host this dock starts for new terminals.
    pub pty_host_build: String,
    /// Whether the dock understands `--takeover`. Always true when this op is
    /// answered at all.
    pub takeover: bool,
    /// Dock terminals whose shell is still running.
    pub live_terminals: usize,
    /// Plan approvals waiting in the dock's plan window. A takeover hands
    /// these back to the terminal's own prompt.
    pub pending_plans: usize,
    /// See `FEATURES`.
    pub features: Vec<&'static str>,
}

/// One reply line. `terminal` is present only on a successful `term_open`,
/// `app` only on a successful `app_info`, `pcs` only for `pc_list`, and `error`
/// only when `ok` is false. A `session_list` for a PC that is not reachable
/// fails, and still carries `pc` and the `sessions` that were known last.
#[derive(Debug, Default, Serialize)]
pub struct Reply {
    pub api_version: u32,
    /// The request's own `request_id`, echoed so a client can pair replies with
    /// requests. Null when the request had none or could not be parsed.
    pub request_id: Option<String>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<AppInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pc: Option<PcRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<SessionRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pcs: Option<Vec<PcRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

impl Reply {
    fn ok(request_id: Option<String>, terminal: Option<TerminalRef>) -> Self {
        Reply { api_version: API_VERSION, request_id, ok: true, terminal, ..Default::default() }
    }

    fn err(request_id: Option<String>, code: ErrorCode, message: impl Into<String>) -> Self {
        Reply {
            api_version: API_VERSION,
            request_id,
            error: Some(ApiError { code, message: message.into() }),
            ..Default::default()
        }
    }
}

/// The request in `line` if it is a control request: a JSON object with an
/// `op` key. `None` for everything else, which keeps the hook-event path.
pub fn parse_line(line: &str) -> Option<serde_json::Value> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    value.get("op")?;
    Some(value)
}

/// Carry out one control request and build its reply. Never fails: every
/// problem becomes an error reply. PTY spawn and teardown block, and so does
/// waiting for another PC, so they run on a blocking worker instead of the pipe
/// server's async task.
pub async fn handle<R: Runtime>(app: &AppHandle<R>, request: Value) -> Value {
    let request_id = text_field(&request, "request_id");
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || match request.get("pc") {
        None => answer(&app, request, false),
        Some(Value::String(pc)) => {
            let pc = pc.clone();
            pass_on(&app, &pc, request)
        }
        Some(_) => to_value(&Reply::err(
            text_field(&request, "request_id"),
            ErrorCode::InvalidRequest,
            "`pc` must be a string.",
        )),
    })
    .await
    .unwrap_or_else(|e| to_value(&Reply::err(request_id, ErrorCode::SpawnFailed, format!("Request failed: {e}"))))
}

/// Carries out a request that a dock on another PC passed on. It never shows a
/// window here, because the user sits at the other PC.
pub fn answer_other_pc<R: Runtime>(app: &AppHandle<R>, request: Value) -> Value {
    answer(app, request, true)
}

fn text_field(request: &Value, name: &str) -> Option<String> {
    request.get(name).and_then(Value::as_str).map(str::to_string)
}

fn to_value(reply: &Reply) -> Value {
    serde_json::to_value(reply).unwrap_or_default()
}

/// Carries out a request on this PC.
fn answer<R: Runtime>(app: &AppHandle<R>, request: Value, from_other_pc: bool) -> Value {
    let request_id = text_field(&request, "request_id");
    let op_name = text_field(&request, "op").unwrap_or_else(|| "?".to_string());
    let reply = match serde_json::from_value::<Op>(request) {
        Err(e) => {
            // The error can quote the command, so it goes only to the caller.
            logging::log(&format!("TERM api op={op_name} -> bad request"));
            let message = format!("Bad request: {e}");
            return to_value(&Reply::err(request_id, ErrorCode::InvalidRequest, message));
        }
        Ok(op) => run(app, request_id.clone(), op, from_other_pc),
    };
    // Tools ask for these again and again, and they change nothing.
    if !(reply.ok && matches!(op_name.as_str(), "session_list" | "pc_list")) {
        logging::log(&format!(
            "TERM api op={op_name} request={} -> {}",
            request_id.as_deref().unwrap_or("-"),
            match (&reply.terminal, &reply.error) {
                (Some(t), _) => format!("ok id={}{}", t.id, if t.existing { " (existing)" } else { "" }),
                (None, Some(e)) => format!("{:?}: {}", e.code, e.message),
                (None, None) => "ok".to_string(),
            }
        ));
    }
    to_value(&reply)
}

/// Has the dock on `pc` carry out the request.
fn pass_on<R: Runtime>(app: &AppHandle<R>, pc: &str, mut request: Value) -> Value {
    let request_id = text_field(&request, "request_id");
    let op_name = text_field(&request, "op").unwrap_or_else(|| "?".to_string());
    let Some(mgr) = app.try_state::<RemoteManager>() else {
        return to_value(&Reply::err(request_id, ErrorCode::SpawnFailed, "Claude Dock is still starting up."));
    };
    let view = mgr.list().into_iter().find(|p| p.id == pc);
    if op_name == "session_list" {
        return to_value(&other_sessions(request_id, view));
    }
    let focus = request.get("focus").and_then(Value::as_bool).unwrap_or(true);
    if let Some(fields) = request.as_object_mut() {
        fields.remove("pc");
    }
    let outcome = if request.to_string().len() > MAX_PASSED_ON {
        Err((ErrorCode::InvalidRequest, "The request is too large for another PC.".to_string()))
    } else {
        mgr.ask(pc, Action::Control { request }).map_err(|e| (code_of(&e), e.to_string()))
    };
    let mut reply = match outcome {
        Ok(done) => done.reply.unwrap_or_else(|| {
            to_value(&Reply::err(request_id, ErrorCode::NoAnswer, "The dock there gave no reply."))
        }),
        Err((code, message)) => to_value(&Reply::err(request_id, code, message)),
    };
    if let Some(code) = reply.pointer_mut("/error/code") {
        if serde_json::from_value::<ErrorCode>(code.clone()).is_err() {
            *code = serde_json::to_value(ErrorCode::Unsupported).unwrap_or_default();
        }
    }
    // The messages can name folders of the other PC, so only the code is logged.
    logging::log(&format!(
        "TERM api op={op_name} pc={pc} -> {}",
        reply.pointer("/error/code").and_then(Value::as_str).unwrap_or("ok")
    ));
    if let Some(terminal) = reply.get_mut("terminal").and_then(Value::as_object_mut) {
        terminal.insert("pc".into(), pc.into());
        let id = terminal.get("id").and_then(Value::as_str).map(str::to_string);
        let is_new = terminal.get("existing").is_none();
        if let (true, true, Some(id)) = (focus, is_new, id) {
            // The terminal is open there, whether or not it can be shown here.
            if let Err(e) = mgr.show_new(app, pc, &id) {
                logging::log(&format!("TERM api could not show {id} of pc={pc}: {e}"));
            }
        }
    }
    reply
}

fn code_of(e: &AskError) -> ErrorCode {
    match e {
        AskError::NotSetUp | AskError::Refused(_) => ErrorCode::InvalidRequest,
        AskError::Unreachable => ErrorCode::Unreachable,
        AskError::Unsupported(_) => ErrorCode::Unsupported,
        AskError::NoAnswer(_) => ErrorCode::NoAnswer,
    }
}

/// The sessions of another PC, from the list that its dock sends after every
/// change. Their times are already on this PC's clock.
fn other_sessions(request_id: Option<String>, pc: Option<PcView>) -> Reply {
    let Some(pc) = pc else {
        return Reply::err(request_id, ErrorCode::InvalidRequest, AskError::NotSetUp.to_string());
    };
    let known = PcRef::from(&pc);
    let reply = if !known.reachable {
        Reply::err(request_id, ErrorCode::Unreachable, AskError::Unreachable.to_string())
    } else if !pc.sessions_known {
        Reply::err(request_id, ErrorCode::Unreachable, "That PC hasn't sent its sessions yet.")
    } else {
        Reply::ok(request_id, None)
    };
    let sessions = pc.sessions.iter().map(|s| SessionRef::from(&s.session)).collect();
    Reply { pc: Some(known), sessions: Some(sessions), ..reply }
}

/// The variables in `env`. The error names a variable, never its value.
fn read_env(env: Value) -> Result<Vec<(String, String)>, String> {
    let fields = match env {
        Value::Null => return Ok(Vec::new()),
        Value::Object(fields) => fields,
        _ => return Err("`env` must be an object with a string for each name.".to_string()),
    };
    fields
        .into_iter()
        .map(|(name, value)| match value {
            Value::String(value) => Ok((name, value)),
            _ => Err(format!("The value of {name:?} in `env` must be a string.")),
        })
        .collect()
}

/// Checks a `request_key`, which is stored with the terminal.
fn check_key(key: &str) -> Result<(), String> {
    if key.trim().is_empty() || key.chars().count() > MAX_KEY || key.chars().any(char::is_control) {
        return Err(format!("`request_key` must have 1 to {MAX_KEY} characters and no control characters."));
    }
    Ok(())
}

/// What `term_type` sends to the terminal, piece by piece.
fn typed_pieces(text: Option<String>, keys: &[Key]) -> Result<Vec<String>, String> {
    if keys.len() > MAX_KEYS {
        return Err(format!("At most {MAX_KEYS} keys can be pressed in one request."));
    }
    let text = text.filter(|t| !t.is_empty());
    if let Some(c) = text.iter().flat_map(|t| t.chars()).find(|c| c.is_control()) {
        return Err(format!("The text must be one line with no control characters (found U+{:04X}).", c as u32));
    }
    let pieces: Vec<String> = text.into_iter().chain(keys.iter().map(|k| k.sequence().to_string())).collect();
    if pieces.is_empty() {
        return Err("Give `text`, `keys` or both.".to_string());
    }
    Ok(pieces)
}

fn run<R: Runtime>(app: &AppHandle<R>, request_id: Option<String>, op: Op, from_other_pc: bool) -> Reply {
    let (Some(mgr), Some(pids)) = (app.try_state::<TermManager>(), app.try_state::<ShellPids>())
    else {
        return Reply::err(request_id, ErrorCode::SpawnFailed, "Claude Dock is still starting up.");
    };
    match op {
        Op::TermOpen { cwd, command, argv, title, focus, env, request_key } => {
            let checked = read_env(env).and_then(|env| {
                term::check_env(&env)?;
                request_key.as_deref().map_or(Ok(()), check_key).map(|()| env)
            });
            let env = match checked {
                Ok(env) => env,
                Err(message) => return Reply::err(request_id, ErrorCode::InvalidRequest, message),
            };
            let open = match plan_open(&cwd, command, argv) {
                Ok(open) => open,
                Err(message) => return Reply::err(request_id, ErrorCode::InvalidRequest, message),
            };
            let startup = match &open.line {
                Some(line) => Startup::Command(line),
                None => Startup::Shell,
            };
            // Validation above already covered the folder and the line, so any
            // error left is the PTY or the shell failing to start.
            let select = focus.unwrap_or(true) && !from_other_pc;
            let tool = ToolStart { key: request_key, env };
            match mgr.create_for_tool(app, pids.inner(), &open.cwd, startup, title.as_deref(), select, tool) {
                Ok((info, existing)) => Reply::ok(
                    request_id,
                    Some(TerminalRef {
                        id: info.id,
                        cwd: info.cwd,
                        title: info.title,
                        shell_pid: info.shell_pid,
                        existing,
                    }),
                ),
                Err(ToolStartError::Closed) => Reply::err(
                    request_id,
                    ErrorCode::NotFound,
                    "The terminal that this request key opened has been closed.",
                ),
                Err(ToolStartError::Failed(message)) => Reply::err(request_id, ErrorCode::SpawnFailed, message),
            }
        }
        Op::TermType { id, text, keys } => {
            let pieces = match typed_pieces(text, &keys) {
                Ok(pieces) => pieces,
                Err(message) => return Reply::err(request_id, ErrorCode::InvalidRequest, message),
            };
            match mgr.tool_input(&id, &pieces) {
                Ok(()) => Reply::ok(request_id, None),
                Err(ToolInputError::Gone(message)) => Reply::err(request_id, ErrorCode::NotFound, message),
                Err(ToolInputError::NotAllowed) => Reply::err(
                    request_id,
                    ErrorCode::NotAllowed,
                    "The user opened that terminal. Programs can type only into terminals that they opened.",
                ),
            }
        }
        Op::SessionList if !crate::remote::server::sessions_known(app) => {
            Reply::err(request_id, ErrorCode::SpawnFailed, "Claude Dock is still starting up.")
        }
        Op::SessionList => {
            let sessions = app
                .try_state::<crate::state::SessionRegistry>()
                .map(|reg| crate::state::read_registry(&reg).iter().map(|s| SessionRef::from(&RemoteSession::from(s))).collect())
                .unwrap_or_default();
            Reply { sessions: Some(sessions), ..Reply::ok(request_id, None) }
        }
        Op::PcList => {
            let pcs = app
                .try_state::<RemoteManager>()
                .map(|mgr| mgr.list().iter().map(PcRef::from).collect())
                .unwrap_or_default();
            Reply { pcs: Some(pcs), ..Reply::ok(request_id, None) }
        }
        // `close` fails only when the id is not open.
        Op::TermClose { id } => match mgr.close(app, pids.inner(), &id) {
            Ok(()) => Reply::ok(request_id, None),
            Err(message) => Reply::err(request_id, ErrorCode::NotFound, message),
        },
        Op::AppInfo => {
            let pending_plans = app
                .try_state::<crate::plan::PlanManager>()
                .map(|p| p.payload().plans.len())
                .unwrap_or(0);
            let info = AppInfo {
                pid: std::process::id(),
                exe: std::env::current_exe()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                debug: crate::devbuild::IS_DEBUG,
                pty_host_build: crate::ptyhost::proto::BUILD_ID.to_string(),
                takeover: true,
                live_terminals: mgr.live_count(),
                pending_plans,
                features: FEATURES.to_vec(),
            };
            Reply { app: Some(info), ..Reply::ok(request_id, None) }
        }
    }
}

/// A validated `term_open`: the normalized folder and the line to type, if any.
#[derive(Debug, PartialEq)]
struct OpenPlan {
    cwd: String,
    line: Option<String>,
}

/// Check a `term_open` request's folder and command before anything spawns.
/// The error string is the `invalid_request` message.
fn plan_open(cwd: &str, command: Option<String>, argv: Option<Vec<String>>) -> Result<OpenPlan, String> {
    let cwd = term::normalize_cwd(cwd)?;
    let line = match (command, argv) {
        (Some(_), Some(_)) => return Err("Give either `command` or `argv`, not both.".to_string()),
        (Some(command), None) => Some(command),
        (None, Some(argv)) if argv.is_empty() => {
            return Err("`argv` must name at least the program to run.".to_string())
        }
        (None, Some(argv)) => Some(powershell_line(&argv)),
        (None, None) => None,
    };
    if let Some(line) = &line {
        term::check_command_line(line)?;
    }
    let line = line.map(|l| l.trim().to_string()).filter(|l| !l.is_empty());
    Ok(OpenPlan { cwd, line })
}

/// `argv` as one PowerShell command line: the call operator, then each element
/// as a single-quoted literal, as in `& 'C:\tools\start.ps1' 'it''s'`. Inside
/// single quotes PowerShell expands nothing, and the only character to escape is
/// the quote itself, which is doubled. PowerShell also accepts the curly quotes
/// U+2018 to U+201B as single quotes, so those are doubled too.
pub(crate) fn powershell_line(argv: &[String]) -> String {
    let mut line = String::from("&");
    for arg in argv {
        line.push_str(" '");
        for c in arg.chars() {
            if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
                line.push(c);
            }
            line.push(c);
        }
        line.push('\'');
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> String {
        let dir = std::env::temp_dir().join(format!("claudedock-control-test-{tag}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn powershell_line_single_quotes_every_element() {
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(powershell_line(&argv(&["claude"])), "& 'claude'");
        assert_eq!(
            powershell_line(&argv(&[r"C:\My Tools\start.ps1", "-Task", "3"])),
            r"& 'C:\My Tools\start.ps1' '-Task' '3'"
        );
        // `$` and backticks are literal inside single quotes; only quotes double.
        assert_eq!(powershell_line(&argv(&["it's $HOME `n"])), "& 'it''s $HOME `n'");
        assert_eq!(powershell_line(&argv(&["a\u{2019}b"])), "& 'a\u{2019}\u{2019}b'");
        assert_eq!(powershell_line(&argv(&[""])), "& ''");
    }

    #[test]
    fn plan_open_accepts_command_argv_or_neither() {
        let dir = temp_dir("plan-ok");
        let p = plan_open(&dir, Some(" claude ".into()), None).unwrap();
        assert_eq!(p.line.as_deref(), Some("claude"));
        let p = plan_open(&dir, None, Some(vec!["pwsh".into(), "-File".into(), "x.ps1".into()])).unwrap();
        assert_eq!(p.line.as_deref(), Some("& 'pwsh' '-File' 'x.ps1'"));
        assert_eq!(plan_open(&dir, None, None).unwrap().line, None);
        // A blank command is a bare shell, not an error.
        assert_eq!(plan_open(&dir, Some("   ".into()), None).unwrap().line, None);
    }

    #[test]
    fn plan_open_rejects_bad_requests() {
        let dir = temp_dir("plan-bad");
        assert!(plan_open(&dir, Some("a".into()), Some(vec!["b".into()])).is_err());
        assert!(plan_open(&dir, None, Some(vec![])).is_err());
        assert!(plan_open(&dir, Some("echo a\recho b".into()), None).is_err());
        // Quoting does not make a newline safe: it would still press Enter.
        assert!(plan_open(&dir, None, Some(vec!["a\nb".into()])).is_err());
        assert!(plan_open(r"Q:\definitely\not\a\real\dir", None, None).is_err());
        assert!(plan_open("", None, None).is_err());
    }

    #[test]
    fn parse_line_picks_out_only_control_requests() {
        assert!(parse_line(r#"{"op":"term_close","id":"t1"}"#).is_some());
        assert!(parse_line(r#"{"schema_version":2,"ts":1,"event":"Stop"}"#).is_none());
        assert!(parse_line("not json").is_none());
        assert!(parse_line(r#"["op"]"#).is_none());
    }

    #[test]
    fn requests_deserialize_with_defaults_and_ignore_unknown_fields() {
        let op: Op = serde_json::from_str(
            r#"{"op":"term_open","request_id":"r1","cwd":"D:\\x","future_field":1}"#,
        )
        .unwrap();
        match op {
            Op::TermOpen { cwd, command, argv, title, focus, env, request_key } => {
                assert!(env.is_null() && request_key.is_none());
                assert_eq!(cwd, r"D:\x");
                assert!(command.is_none() && argv.is_none() && title.is_none() && focus.is_none());
            }
            other => panic!("wrong op: {other:?}"),
        }
        assert!(serde_json::from_str::<Op>(r#"{"op":"term_explode"}"#).is_err());
        assert!(serde_json::from_str::<Op>(r#"{"op":"term_close"}"#).is_err(), "id is required");
        assert!(serde_json::from_str::<Op>(r#"{"op":"term_open"}"#).is_err(), "cwd is required");
    }

    /// The exact shapes docs/terminal-api.md shows. A failure here means the
    /// doc and the code disagree.
    #[test]
    fn replies_serialize_to_the_documented_shape() {
        let ok = Reply::ok(
            Some("r1".into()),
            Some(TerminalRef {
                id: "t1761400000000-0".into(),
                cwd: r"D:\Dev\X".into(),
                title: "X".into(),
                shell_pid: 1234,
                existing: false,
            }),
        );
        assert_eq!(
            serde_json::to_value(&ok).unwrap(),
            serde_json::json!({
                "api_version": 1, "request_id": "r1", "ok": true,
                "terminal": {"id": "t1761400000000-0", "cwd": "D:\\Dev\\X", "title": "X", "shell_pid": 1234}
            })
        );
        assert_eq!(
            serde_json::to_value(Reply::ok(Some("r2".into()), None)).unwrap(),
            serde_json::json!({"api_version": 1, "request_id": "r2", "ok": true})
        );
        let err = Reply::err(None, ErrorCode::NotFound, "That terminal is no longer open.");
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            serde_json::json!({
                "api_version": 1, "request_id": null, "ok": false,
                "error": {"code": "not_found", "message": "That terminal is no longer open."}
            })
        );
        let info = Reply {
            app: Some(AppInfo {
                pid: 42,
                exe: r"C:\Dock\claudedock.exe".into(),
                debug: false,
                pty_host_build: "0123456789abcdef".into(),
                takeover: true,
                live_terminals: 3,
                pending_plans: 0,
                features: FEATURES.to_vec(),
            }),
            ..Reply::ok(Some("r4".into()), None)
        };
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            serde_json::json!({
                "api_version": 1, "request_id": "r4", "ok": true,
                "app": {"pid": 42, "exe": "C:\\Dock\\claudedock.exe", "debug": false,
                        "pty_host_build": "0123456789abcdef", "takeover": true,
                        "live_terminals": 3, "pending_plans": 0,
                        "features": ["pc", "env", "request_key"]}
            })
        );
    }

    #[test]
    fn term_type_sends_the_text_and_then_each_key() {
        let op: Op = serde_json::from_str(r#"{"op":"term_type","id":"t1","text":"yes","keys":["down","enter"]}"#).unwrap();
        let Op::TermType { text, keys, .. } = op else { panic!("wrong op") };
        assert_eq!(typed_pieces(text, &keys).unwrap(), ["yes", "\x1b[B", "\r"]);
        assert!(typed_pieces(Some("a\rb".into()), &[]).is_err());
        assert!(typed_pieces(Some(String::new()), &[]).is_err());
        assert!(typed_pieces(None, &[Key::Down; MAX_KEYS + 1]).is_err());
        assert!(serde_json::from_str::<Op>(r#"{"op":"term_type","id":"t1","keys":["f13"]}"#).is_err());
    }

    #[test]
    fn a_session_is_listed_with_one_plain_state() {
        let session = |json: Value| SessionRef::from(&serde_json::from_value::<RemoteSession>(json).unwrap());
        let s = session(serde_json::json!({"id": "s", "terminal": "t1", "cwd": "c", "host": "Dock",
            "activity": "waiting", "waiting_message": "m", "ai_title": "Title", "name": "n"}));
        assert_eq!((s.state, s.name.as_deref(), s.waiting_for.as_deref()), ("needs_answer", Some("Title"), Some("m")));
        for (activity, ended, state) in
            [("background", None, "working"), ("unseen", None, "idle"), ("busy", Some(5), "ended"), ("dreaming", None, "unknown")]
        {
            let s = session(serde_json::json!({"id": "s", "cwd": "c", "host": "CLI", "activity": activity, "ended_at": ended}));
            assert_eq!(s.state, state);
        }
    }

    #[test]
    fn a_wrong_env_is_refused_without_its_value() {
        assert_eq!(read_env(Value::Null).unwrap(), []);
        assert_eq!(read_env(serde_json::json!({"A": "b"})).unwrap(), [("A".to_string(), "b".to_string())]);
        for bad in [serde_json::json!("TOKEN=12345"), serde_json::json!({"PIN": 12345}), serde_json::json!(["12345"])] {
            assert!(!read_env(bad).unwrap_err().contains("12345"));
        }
    }

    #[test]
    fn a_request_key_is_short_and_plain() {
        assert!(check_key("job-7/attempt 1").is_ok());
        assert!([" ", "a\nb", &"x".repeat(MAX_KEY + 1)].iter().all(|k| check_key(k).is_err()));
    }

    #[test]
    fn app_info_parses_with_no_other_fields() {
        let op: Op = serde_json::from_value(serde_json::json!({"op": "app_info", "request_id": "x"})).unwrap();
        assert!(matches!(op, Op::AppInfo));
    }
}
