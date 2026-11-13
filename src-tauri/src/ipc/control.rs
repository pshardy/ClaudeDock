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
// Opening a terminal here does exactly what the panel's "new terminal" does
// (`TermManager::create`), except that the caller's line is typed into the
// shell instead of `claude`.

use crate::logging;
use crate::term::{self, ShellPids, Startup, TermManager};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};

/// Version of the control protocol, sent in every reply. Bump it only on a
/// change that breaks an existing client; added optional fields do not count.
pub const API_VERSION: u32 = 1;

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
    },
    /// Close the dock terminal whose id `term_open` returned.
    TermClose { id: String },
    /// Describe the running dock. scripts/upgrade-release.ps1 uses this to
    /// find out whether the dock can hand over to a new build without closing
    /// its terminals. A dock built before this op existed answers
    /// `invalid_request`, which tells the script it cannot.
    AppInfo,
}

/// Why a request failed. Serialized as the `error.code` string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The request itself is wrong: bad JSON shape, an unknown op, a bad
    /// command, or a `cwd` that is not an existing folder.
    InvalidRequest,
    /// `term_close` named a terminal that is not open, because the user closed
    /// it, an earlier request closed it, or the dock restarted since.
    NotFound,
    /// The request was valid but the pseudo-terminal or shell failed to start.
    SpawnFailed,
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
}

/// One reply line. `terminal` is present only on a successful `term_open`,
/// `app` only on a successful `app_info`, and `error` only when `ok` is false.
#[derive(Debug, Serialize)]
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
    pub error: Option<ApiError>,
}

impl Reply {
    fn ok(request_id: Option<String>, terminal: Option<TerminalRef>) -> Self {
        Reply { api_version: API_VERSION, request_id, ok: true, terminal, app: None, error: None }
    }

    fn err(request_id: Option<String>, code: ErrorCode, message: impl Into<String>) -> Self {
        Reply {
            api_version: API_VERSION,
            request_id,
            ok: false,
            terminal: None,
            app: None,
            error: Some(ApiError { code, message: message.into() }),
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
/// problem becomes an error reply. PTY spawn and teardown block, so they run on
/// a blocking worker instead of the pipe server's async task.
pub async fn handle<R: Runtime>(app: &AppHandle<R>, request: serde_json::Value) -> Reply {
    let request_id = request
        .get("request_id")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let op_name = request
        .get("op")
        .and_then(|v| v.as_str())
        .unwrap_or("?")
        .to_string();
    let reply = match serde_json::from_value::<Op>(request) {
        Err(e) => Reply::err(request_id.clone(), ErrorCode::InvalidRequest, format!("Bad request: {e}")),
        Ok(op) => {
            let app = app.clone();
            let rid = request_id.clone();
            tauri::async_runtime::spawn_blocking(move || run(&app, rid, op))
                .await
                .unwrap_or_else(|e| {
                    Reply::err(request_id.clone(), ErrorCode::SpawnFailed, format!("Request failed: {e}"))
                })
        }
    };
    logging::log(&format!(
        "TERM api op={op_name} request={} -> {}",
        request_id.as_deref().unwrap_or("-"),
        match (&reply.terminal, &reply.error) {
            (Some(t), _) => format!("ok id={}", t.id),
            (None, Some(e)) => format!("{:?}: {}", e.code, e.message),
            (None, None) => "ok".to_string(),
        }
    ));
    reply
}

fn run<R: Runtime>(app: &AppHandle<R>, request_id: Option<String>, op: Op) -> Reply {
    let (Some(mgr), Some(pids)) = (app.try_state::<TermManager>(), app.try_state::<ShellPids>())
    else {
        return Reply::err(request_id, ErrorCode::SpawnFailed, "Claude Dock is still starting up.");
    };
    match op {
        Op::TermOpen { cwd, command, argv, title, focus } => {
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
            match mgr.create(app, pids.inner(), &open.cwd, startup, title.as_deref(), focus.unwrap_or(true)) {
                Ok(info) => Reply::ok(
                    request_id,
                    Some(TerminalRef {
                        id: info.id,
                        cwd: info.cwd,
                        title: info.title,
                        shell_pid: info.shell_pid,
                    }),
                ),
                Err(message) => Reply::err(request_id, ErrorCode::SpawnFailed, message),
            }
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
            Op::TermOpen { cwd, command, argv, title, focus } => {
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
            }),
            ..Reply::ok(Some("r4".into()), None)
        };
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            serde_json::json!({
                "api_version": 1, "request_id": "r4", "ok": true,
                "app": {"pid": 42, "exe": "C:\\Dock\\claudedock.exe", "debug": false,
                        "pty_host_build": "0123456789abcdef", "takeover": true,
                        "live_terminals": 3, "pending_plans": 0}
            })
        );
    }

    #[test]
    fn app_info_parses_with_no_other_fields() {
        let op: Op = serde_json::from_value(serde_json::json!({"op": "app_info", "request_id": "x"})).unwrap();
        assert!(matches!(op, Op::AppInfo));
    }
}
