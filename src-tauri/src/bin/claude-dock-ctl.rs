// claude-dock-ctl.exe — command-line client for Claude Dock's terminal control
// API. Scripts and Claude sessions use it to open a dock terminal that runs a
// given command, and later to close that terminal again.
//
// It speaks the control protocol on the dock's named pipe `\\.\pipe\claude-dock`
// (see src/ipc/control.rs and docs/terminal-api.md, which is the contract). Like
// the hook helper, it is NOT linked against the Tauri lib, so it builds the
// request JSON by hand; keep it in sync with `ipc::control` when either changes.
//
// One run sends one request and waits for its one reply line. On success,
// `term open` prints the new terminal as one JSON line on stdout; its `id` is
// the handle for `term close`. Errors go to stderr, and the exit code says what
// kind of failure it was (see `HELP`).

use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The dock's named pipe. A debug build of this tool controls a debug dock
/// only. Keep in step with `ipc::named_pipe::PIPE_NAME`.
#[cfg(not(debug_assertions))]
const PIPE_NAME: &str = r"\\.\pipe\claude-dock";
#[cfg(debug_assertions)]
const PIPE_NAME: &str = r"\\.\pipe\claude-dock-dev";

/// How long to keep retrying while every pipe instance is busy. The dock keeps
/// one idle instance and makes the next as soon as a client connects, so a busy
/// pipe clears within milliseconds unless many clients connect at once.
const BUSY_RETRY_FOR: Duration = Duration::from_secs(2);
const BUSY_RETRY_EVERY: Duration = Duration::from_millis(50);
/// How long to wait for the reply. Opening a terminal takes well under a
/// second; this only bounds a dock that is running but wedged.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Windows' ERROR_PIPE_BUSY: every instance of the pipe is serving a client.
const ERROR_PIPE_BUSY: i32 = 231;

const EXIT_REJECTED: u8 = 1;
const EXIT_NO_DOCK: u8 = 2;
const EXIT_NOT_FOUND: u8 = 3;
const EXIT_USAGE: u8 = 64;

const HELP: &str = r#"claude-dock-ctl - open and close Claude Dock terminals from scripts

USAGE
  claude-dock-ctl term open --cwd <folder> [--command "<line>"] [--title <name>] [--no-focus]
  claude-dock-ctl term open --cwd <folder> [--title <name>] [--no-focus] -- <program> [args...]
  claude-dock-ctl term close <id>
  claude-dock-ctl app info
  claude-dock-ctl --help

term open
  Opens a dock terminal in <folder>, the same way the dock's "new terminal"
  button does: a PowerShell starts there, and the dock types your command
  into it and presses Enter. The shell stays open after the command exits,
  so the output stays readable and the user can keep working in it.

  --cwd <folder>      Required. An existing folder. A file path opens its
                      parent folder.
  --command "<line>"  One PowerShell command line, typed verbatim. It must not
                      contain control characters such as newline or tab.
                      Example: --command ".\start-agent.ps1 -Task 3"
  -- <program> [args...]
                      Instead of --command: everything after `--` is one
                      program and its arguments. Each is quoted for
                      PowerShell, so spaces and quotes are passed through
                      exactly. Example: -- claude --model opus "fix the tests"
  --title <name>      Name shown for the terminal in the dock. By default it
                      is the folder name. While a Claude session runs in the
                      terminal, the dock shows the session's title instead.
  --no-focus          Add the terminal without showing it. By default the new
                      terminal is selected, which shows the dock and focuses
                      the terminal, exactly like opening one from the dock.

  With neither --command nor `--`, the terminal opens with nothing typed.

  On success, prints one JSON line to stdout:
    {"id":"t1761400000000-0","cwd":"D:\\Dev\\X","title":"X","shell_pid":1234}
  Keep "id": it is the handle that `term close` takes.

term close <id>
  Closes the terminal with that id. This ends the shell and everything
  running in it, including a Claude session; the conversation itself can
  still be resumed later with `claude --resume`. Prints nothing on success.

app info
  Prints one JSON line describing the running dock: its pid, its exe path,
  whether it is a debug build, the build id of its terminal host, whether it
  can hand over to a newer build (`takeover`), and how many terminals and
  plan approvals it holds. scripts/upgrade-release.ps1 uses it. A dock built
  before this command existed rejects it with exit code 1.

HANDLES
  A handle is valid until the terminal is closed, by you or by the user.
  Terminals run in Claude Dock's terminal host, so they and their handles
  survive the dock restarting or being upgraded. Quitting the dock with
  "Close terminals" closes them. Closing a handle that is no longer open
  exits with code 3, which a caller can treat as "already closed".

ENVIRONMENT
  Every dock terminal's shell has these variables:
  CLAUDE_DOCK_TERMINAL_ID  The terminal's own handle, so a script or Claude
                           session inside it can close or report it.
  CLAUDE_DOCK_CTL          Full path of this program.

EXIT CODES
  0   Success.
  1   The dock rejected the request (bad folder or command), or the shell
      failed to start. The reason is printed to stderr.
  2   Claude Dock is not running, or it did not answer within 10 seconds.
  3   term close: no terminal with that id is open.
  64  The command line given to claude-dock-ctl is wrong.

PROTOCOL
  This program is a thin client for a JSON-lines protocol on the named pipe
  \\.\pipe\claude-dock. Any language can use it directly. The full reference
  is docs/terminal-api.md in the Claude Dock repository.
"#;

/// What the command line asked for.
#[derive(Debug, PartialEq)]
enum Cli {
    Help,
    Open {
        cwd: String,
        command: Option<String>,
        argv: Option<Vec<String>>,
        title: Option<String>,
        focus: bool,
    },
    Close {
        id: String,
    },
    AppInfo,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match parse_args(&args) {
        Ok(cli) => cli,
        Err(message) => {
            eprintln!("claude-dock-ctl: {message}");
            eprintln!("Run `claude-dock-ctl --help` for usage.");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let request = match &cli {
        Cli::Help => {
            // HELP names the release pipe. A debug build prints its own.
            print!("{}", HELP.replace(r"\\.\pipe\claude-dock.", &format!("{PIPE_NAME}.")));
            return ExitCode::SUCCESS;
        }
        _ => build_request(&cli, &mint_request_id()),
    };
    let reply = match send(&request) {
        Ok(reply) => reply,
        Err(message) => {
            eprintln!("claude-dock-ctl: {message}");
            return ExitCode::from(EXIT_NO_DOCK);
        }
    };
    report(&cli, &reply)
}

/// Parse the arguments after the program name.
fn parse_args(args: &[String]) -> Result<Cli, String> {
    let mut it = args.iter().map(String::as_str);
    match it.next() {
        None | Some("--help" | "-h" | "help") => return Ok(Cli::Help),
        Some("term") => {}
        Some("app") => {
            let rest: Vec<&str> = it.collect();
            return match rest.as_slice() {
                ["info"] => Ok(Cli::AppInfo),
                ["--help" | "-h"] | [] => Ok(Cli::Help),
                _ => Err("the only app command is `app info`".to_string()),
            };
        }
        Some(other) => return Err(format!("unknown command `{other}`")),
    }
    match it.next() {
        Some("open") => {}
        Some("close") => {
            let rest: Vec<&str> = it.collect();
            return match rest.as_slice() {
                ["--help" | "-h"] => Ok(Cli::Help),
                [id] if !id.starts_with('-') => Ok(Cli::Close { id: id.to_string() }),
                [] => Err("`term close` needs the terminal id".to_string()),
                _ => Err("`term close` takes exactly one terminal id".to_string()),
            };
        }
        None | Some("--help" | "-h") => return Ok(Cli::Help),
        Some(other) => return Err(format!("unknown term command `{other}`")),
    }

    let mut cwd = None;
    let mut command = None;
    let mut argv = None;
    let mut title = None;
    let mut focus = true;
    while let Some(arg) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .map(str::to_string)
                .ok_or_else(|| format!("`{name}` needs a value"))
        };
        match arg {
            "--cwd" => cwd = Some(value("--cwd")?),
            "--command" => command = Some(value("--command")?),
            "--title" => title = Some(value("--title")?),
            "--no-focus" => focus = false,
            "--help" | "-h" => return Ok(Cli::Help),
            "--" => {
                let rest: Vec<String> = it.by_ref().map(str::to_string).collect();
                if rest.is_empty() {
                    return Err("`--` must be followed by the program to run".to_string());
                }
                argv = Some(rest);
            }
            other => return Err(format!("unknown option `{other}`")),
        }
    }
    let cwd = cwd.ok_or("`term open` needs `--cwd <folder>`")?;
    if command.is_some() && argv.is_some() {
        return Err("give either `--command` or `-- <program> [args...]`, not both".to_string());
    }
    Ok(Cli::Open { cwd, command, argv, title, focus })
}

/// The request line for `cli`, in the shape `ipc::control` reads.
fn build_request(cli: &Cli, request_id: &str) -> serde_json::Value {
    match cli {
        Cli::Open { cwd, command, argv, title, focus } => {
            let mut req = serde_json::json!({
                "op": "term_open",
                "request_id": request_id,
                "cwd": cwd,
                "focus": focus,
            });
            let obj = req.as_object_mut().expect("built as an object");
            if let Some(command) = command {
                obj.insert("command".into(), command.clone().into());
            }
            if let Some(argv) = argv {
                obj.insert("argv".into(), argv.clone().into());
            }
            if let Some(title) = title {
                obj.insert("title".into(), title.clone().into());
            }
            req
        }
        Cli::Close { id } => serde_json::json!({
            "op": "term_close",
            "request_id": request_id,
            "id": id,
        }),
        Cli::AppInfo => serde_json::json!({
            "op": "app_info",
            "request_id": request_id,
        }),
        Cli::Help => serde_json::Value::Null,
    }
}

/// Send one request and return its reply. The error string explains why the
/// dock could not be reached or did not answer.
fn send(request: &serde_json::Value) -> Result<serde_json::Value, String> {
    let mut pipe = open_pipe()?;
    let line = format!("{request}\n");
    pipe.write_all(line.as_bytes())
        .and_then(|()| pipe.flush())
        .map_err(|e| format!("could not send the request to Claude Dock: {e}"))?;

    // The read runs on a worker so a wedged dock cannot hang the caller.
    let want = request.get("request_id").cloned();
    let (tx, rx) = std::sync::mpsc::channel();
    let _worker = std::thread::spawn(move || {
        let reader = std::io::BufReader::new(pipe);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                continue;
            };
            if v.get("request_id") == want.as_ref() {
                let _ = tx.send(v);
                return;
            }
        }
    });
    rx.recv_timeout(REPLY_TIMEOUT).map_err(|_| {
        format!(
            "Claude Dock did not answer within {} seconds",
            REPLY_TIMEOUT.as_secs()
        )
    })
}

/// Connect to the dock's pipe, retrying briefly while every instance is busy.
fn open_pipe() -> Result<std::fs::File, String> {
    let started = Instant::now();
    loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(PIPE_NAME) {
            Ok(pipe) => return Ok(pipe),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && started.elapsed() < BUSY_RETRY_FOR => {
                std::thread::sleep(BUSY_RETRY_EVERY);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err("Claude Dock is not running".to_string());
            }
            Err(e) => return Err(format!("could not connect to Claude Dock: {e}")),
        }
    }
}

/// Print the outcome and pick the exit code.
fn report(cli: &Cli, reply: &serde_json::Value) -> ExitCode {
    if reply.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        if let (Cli::Open { .. }, Some(terminal)) = (cli, reply.get("terminal")) {
            println!("{terminal}");
        }
        if let (Cli::AppInfo, Some(app)) = (cli, reply.get("app")) {
            println!("{app}");
        }
        return ExitCode::SUCCESS;
    }
    let code = reply.pointer("/error/code").and_then(|v| v.as_str()).unwrap_or("unknown");
    let message = reply
        .pointer("/error/message")
        .and_then(|v| v.as_str())
        .unwrap_or("Claude Dock rejected the request.");
    eprintln!("claude-dock-ctl: {message} ({code})");
    ExitCode::from(exit_code_for(code))
}

fn exit_code_for(error_code: &str) -> u8 {
    match error_code {
        "not_found" => EXIT_NOT_FOUND,
        _ => EXIT_REJECTED,
    }
}

/// Unique enough to pair this run's one request with its reply.
fn mint_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("ctl-{}-{nanos}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_app_info_and_builds_its_request() {
        assert_eq!(parse_args(&args(&["app", "info"])).unwrap(), Cli::AppInfo);
        assert!(parse_args(&args(&["app", "other"])).is_err());
        assert_eq!(
            build_request(&Cli::AppInfo, "r1"),
            serde_json::json!({"op": "app_info", "request_id": "r1"})
        );
    }

    #[test]
    fn parses_open_with_a_command_line() {
        let cli = parse_args(&args(&[
            "term", "open", "--cwd", r"D:\Dev\X", "--command", r".\start.ps1 -Task 3", "--title", "Agent 3",
        ]))
        .unwrap();
        assert_eq!(
            cli,
            Cli::Open {
                cwd: r"D:\Dev\X".into(),
                command: Some(r".\start.ps1 -Task 3".into()),
                argv: None,
                title: Some("Agent 3".into()),
                focus: true,
            }
        );
    }

    #[test]
    fn everything_after_double_dash_is_the_program_and_its_arguments() {
        let cli = parse_args(&args(&[
            "term", "open", "--no-focus", "--cwd", "D:\\X", "--", "claude", "--model", "opus", "--title",
        ]))
        .unwrap();
        assert_eq!(
            cli,
            Cli::Open {
                cwd: "D:\\X".into(),
                command: None,
                argv: Some(args(&["claude", "--model", "opus", "--title"])),
                title: None,
                focus: false,
            }
        );
    }

    #[test]
    fn rejects_bad_command_lines() {
        for bad in [
            &["term", "open"][..],
            &["term", "open", "--cwd"],
            &["term", "open", "--cwd", "x", "--command", "a", "--", "b"],
            &["term", "open", "--cwd", "x", "--"],
            &["term", "open", "--cwd", "x", "--bogus"],
            &["term", "close"],
            &["term", "close", "a", "b"],
            &["term", "launch"],
            &["sessions"],
        ] {
            assert!(parse_args(&args(bad)).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn help_is_reachable_from_every_level() {
        for a in [&[][..], &["--help"], &["-h"], &["term"], &["term", "open", "--help"], &["term", "close", "-h"]] {
            assert_eq!(parse_args(&args(a)).unwrap(), Cli::Help, "{a:?}");
        }
    }

    #[test]
    fn requests_match_the_control_protocol() {
        let open = Cli::Open {
            cwd: "D:\\X".into(),
            command: None,
            argv: Some(args(&["claude"])),
            title: None,
            focus: true,
        };
        assert_eq!(
            build_request(&open, "r1"),
            serde_json::json!({"op": "term_open", "request_id": "r1", "cwd": "D:\\X", "focus": true, "argv": ["claude"]})
        );
        assert_eq!(
            build_request(&Cli::Close { id: "t1-0".into() }, "r2"),
            serde_json::json!({"op": "term_close", "request_id": "r2", "id": "t1-0"})
        );
    }

    #[test]
    fn error_codes_map_to_exit_codes() {
        assert_eq!(exit_code_for("not_found"), EXIT_NOT_FOUND);
        assert_eq!(exit_code_for("invalid_request"), EXIT_REJECTED);
        assert_eq!(exit_code_for("spawn_failed"), EXIT_REJECTED);
        assert_eq!(exit_code_for("something_new"), EXIT_REJECTED);
    }
}
