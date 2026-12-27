// claude-dock-ctl.exe — command-line client for Claude Dock's terminal control
// API. Scripts and Claude sessions use it to open a dock terminal that runs a
// given command, to type into it, to list Claude sessions, and to close the
// terminal again. With `--pc`, the dock on another PC does it.
//
// It speaks the control protocol on the dock's named pipe `\\.\pipe\claude-dock`
// (see src/ipc/control.rs and docs/terminal-api.md, which is the contract). Like
// the hook helper, it is NOT linked against the Tauri lib, so it builds the
// request JSON by hand; keep it in sync with `ipc::control` when either changes.
//
// One run sends one request and waits for its one reply line. Before a request
// that an older dock would misunderstand, it asks the dock what it supports. On
// success, `term open` prints the new terminal as one JSON line on stdout; its `id` is
// the handle for `term close`. Errors go to stderr, and the exit code says what
// kind of failure it was (see `HELP`).

#[path = "../pipe_owner.rs"]
mod pipe_owner;

use std::io::{BufRead, Write};
use std::os::windows::fs::OpenOptionsExt;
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
/// The same for a request to another PC. The dock here waits up to 20 seconds
/// for the dock there, and then up to 5 seconds to show a new terminal.
const REMOTE_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// Windows' ERROR_PIPE_BUSY: every instance of the pipe is serving a client.
const ERROR_PIPE_BUSY: i32 = 231;

/// Windows' SECURITY_IDENTIFICATION: the program at the other end of the pipe
/// can see who this user is, but can't act as this user.
const SECURITY_IDENTIFICATION: u32 = 1 << 16;

const EXIT_REJECTED: u8 = 1;
const EXIT_NO_DOCK: u8 = 2;
const EXIT_NOT_FOUND: u8 = 3;
const EXIT_UNREACHABLE: u8 = 4;
const EXIT_NO_ANSWER: u8 = 5;
const EXIT_REMOTE_START_FAILED: u8 = 6;
const EXIT_USAGE: u8 = 64;

const HELP: &str = r#"claude-dock-ctl - use Claude Dock terminals from scripts

USAGE
  claude-dock-ctl term open --cwd <folder> [options] [--command "<line>"]
  claude-dock-ctl term open --cwd <folder> [options] -- <program> [args...]
  claude-dock-ctl term type <id> [--text "<line>"] [--key <name>]... [--no-enter] [--pc <id>]
  claude-dock-ctl term close <id> [--pc <id>]
  claude-dock-ctl session list [--pc <id>]
  claude-dock-ctl pc list
  claude-dock-ctl app info [--pc <id>]
  claude-dock-ctl --help

OTHER PCS
  --pc <id> does the same on another PC that is set up in the dock's
  settings. `pc list` prints the ids. Folders and terminal ids are then those
  of the other PC.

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
  --env <NAME=value>  Set an environment variable in the terminal. Can be
                      repeated. Names that start with CLAUDE_DOCK_ are
                      refused. `--env NAME` takes the value from this
                      program's own environment. Use that for a secret,
                      because other programs can see a command line.
  --request-key <key> Your own name for this request, up to 200 characters.
                      If a terminal was opened with the same key before, it is
                      returned with "existing":true and nothing new starts. So
                      the same request can safely be sent again after exit
                      code 2 or 5. If that terminal has been closed since, the
                      exit code is 3.
  --pc <id>           Open it on another PC. No window opens there. Without
                      --no-focus, the dock here shows the terminal.

  With neither --command nor `--`, the terminal opens with nothing typed.

  On success, prints one JSON line to stdout:
    {"id":"t1761400000000-0","cwd":"D:\\Dev\\X","title":"X","shell_pid":1234}
  Keep "id": it is the handle that `term type` and `term close` take. With
  --pc, the line also has "pc".

term type <id>
  Types into a terminal that was opened with `term open`. Terminals that the
  user opened are refused with exit code 1.

  --text "<line>"     One line of text. Enter is pressed after it, unless
                      --no-enter or --key is given.
  --key <name>        Press a key after the text: enter, escape, tab, up,
                      down, left or right. Can be repeated, up to 20 times.
  Prints nothing on success. That means the text was sent to the terminal, not
  that the program in it has read it.

session list
  Prints one JSON line with every Claude session that the dock lists,
  including the ones that ended recently:
    {"sessions":[{"id":"...","terminal_id":"t1761400000000-0","name":"...",
      "cwd":"...","state":"working","state_since":1761400000000,...}]}
  "state" is working, needs_answer, idle, ended or unknown. "terminal_id" is
  null for a session outside dock terminals. A session appears a few seconds
  after `claude` starts. A question that Claude asks before that, such as
  whether to trust the folder, is seen only in the terminal.
  With --pc, the line also has "pc" with "reachable" and "last_contact". If the
  PC isn't reachable, the exit code is 4, and the line has the sessions that
  were known last. The output is always JSON, and --json is accepted.

pc list
  Prints one JSON line with the other PCs that are set up in the dock:
    {"pcs":[{"id":"desk","name":"Desk","reachable":true,"last_contact":...}]}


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
  1   The dock rejected the request (bad folder or command, a terminal that
      the user opened, or a dock that is too old), or the shell failed to
      start. The reason is printed to stderr.
  2   Claude Dock is not running on this PC, or it did not answer within 10
      seconds, or 30 seconds with --pc.
  3   No terminal with that id is open, or the terminal of that request key
      has been closed.
  4   --pc: the other PC is not reachable, or it has just connected and has
      not sent its sessions yet. Nothing was done.
  5   --pc: the other PC did not answer within 20 seconds, or the connection
      ended first. The request may have been carried out.
  6   --pc: the request was right, but the shell failed to start there.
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
        env: Vec<(String, String)>,
        request_key: Option<String>,
        pc: Option<String>,
    },
    Type {
        id: String,
        text: Option<String>,
        keys: Vec<String>,
        pc: Option<String>,
    },
    Close {
        id: String,
        pc: Option<String>,
    },
    SessionList {
        pc: Option<String>,
    },
    PcList,
    AppInfo {
        pc: Option<String>,
    },
}

impl Cli {
    fn pc(&self) -> Option<&str> {
        match self {
            Cli::Open { pc, .. }
            | Cli::Type { pc, .. }
            | Cli::Close { pc, .. }
            | Cli::SessionList { pc }
            | Cli::AppInfo { pc } => pc.as_deref(),
            Cli::PcList | Cli::Help => None,
        }
    }

    /// The request fields in use that an older dock ignores without a word. It
    /// would open a terminal on this PC that was meant for another one.
    fn needs(&self) -> Vec<&'static str> {
        let mut needs = Vec::new();
        if self.pc().is_some() {
            needs.push("pc");
        }
        if let Cli::Open { env, request_key, .. } = self {
            if !env.is_empty() {
                needs.push("env");
            }
            if request_key.is_some() {
                needs.push("request_key");
            }
        }
        needs
    }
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
    let within = if cli.pc().is_some() { REMOTE_REPLY_TIMEOUT } else { REPLY_TIMEOUT };
    let reply = match check_supported(&cli.needs()).and_then(|missing| match missing {
        Some(missing) => Ok(missing),
        None => send(&request, within),
    }) {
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
            return match it.next() {
                Some("info") => Ok(parse_rest(it, 0, &[])?.map_or(Cli::Help, |r| Cli::AppInfo { pc: r.pc })),
                Some("--help" | "-h") | None => Ok(Cli::Help),
                _ => Err("the only app command is `app info`".to_string()),
            };
        }
        Some("session") => {
            return match it.next() {
                Some("list") => {
                    Ok(parse_rest(it, 0, &["--json"])?.map_or(Cli::Help, |r| Cli::SessionList { pc: r.pc }))
                }
                Some("--help" | "-h") | None => Ok(Cli::Help),
                _ => Err("the only session command is `session list`".to_string()),
            };
        }
        Some("pc") => {
            let rest: Vec<&str> = it.collect();
            return match rest.as_slice() {
                ["list"] | ["list", "--json"] => Ok(Cli::PcList),
                ["--help" | "-h"] | ["list", "--help" | "-h"] | [] => Ok(Cli::Help),
                _ => Err("the only pc command is `pc list`".to_string()),
            };
        }
        Some(other) => return Err(format!("unknown command `{other}`")),
    }
    match it.next() {
        Some("open") => {}
        Some("close") => {
            let Some(mut rest) = parse_rest(it, 1, &[])? else { return Ok(Cli::Help) };
            let id = rest.ids.pop().ok_or("`term close` needs the terminal id")?;
            return Ok(Cli::Close { id, pc: rest.pc });
        }
        Some("type") => {
            let Some(mut rest) = parse_rest(it, 1, &["--text", "--key", "--no-enter"])? else {
                return Ok(Cli::Help);
            };
            let id = rest.ids.pop().ok_or("`term type` needs the terminal id")?;
            if rest.text.is_none() && rest.keys.is_empty() {
                return Err("`term type` needs `--text` or `--key`".to_string());
            }
            if rest.keys.is_empty() && !rest.no_enter {
                rest.keys.push("enter".to_string());
            }
            return Ok(Cli::Type { id, text: rest.text, keys: rest.keys, pc: rest.pc });
        }
        None | Some("--help" | "-h") => return Ok(Cli::Help),
        Some(other) => return Err(format!("unknown term command `{other}`")),
    }

    let mut cwd = None;
    let mut command = None;
    let mut argv = None;
    let mut title = None;
    let mut focus = true;
    let mut env = Vec::new();
    let mut request_key = None;
    let mut pc = None;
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
            "--env" => {
                let given = value("--env")?;
                env.push(match given.split_once('=') {
                    Some((name, value)) => (name.to_string(), value.to_string()),
                    None => {
                        let value = std::env::var(&given)
                            .map_err(|_| format!("`--env {given}`: that variable isn't set here"))?;
                        (given, value)
                    }
                });
            }
            "--request-key" => request_key = Some(value("--request-key")?),
            "--pc" => pc = Some(value("--pc")?),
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
    // The request holds them by name, so a second value would silently win.
    if let Some((name, _)) = env.iter().enumerate().find(|(i, (n, _))| env[..*i].iter().any(|(o, _)| o == n)).map(|(_, e)| e) {
        return Err(format!("`--env` gives {name} twice"));
    }
    Ok(Cli::Open { cwd, command, argv, title, focus, env, request_key, pc })
}

/// The arguments of the commands other than `term open`.
#[derive(Default)]
struct Rest {
    ids: Vec<String>,
    pc: Option<String>,
    text: Option<String>,
    keys: Vec<String>,
    no_enter: bool,
}

/// Reads up to `max_ids` terminal ids, `--pc`, and the options in `allowed`.
/// Returns none when the user asks for help.
fn parse_rest<'a>(
    mut it: impl Iterator<Item = &'a str>,
    max_ids: usize,
    allowed: &[&str],
) -> Result<Option<Rest>, String> {
    let mut rest = Rest::default();
    while let Some(arg) = it.next() {
        if arg.starts_with('-') && !allowed.contains(&arg) && !["--pc", "--help", "-h"].contains(&arg) {
            return Err(format!("unknown option `{arg}`"));
        }
        let mut value = || it.next().map(str::to_string).ok_or_else(|| format!("`{arg}` needs a value"));
        match arg {
            "--help" | "-h" => return Ok(None),
            "--pc" => rest.pc = Some(value()?),
            "--text" => rest.text = Some(value()?),
            "--key" => rest.keys.push(value()?),
            "--no-enter" => rest.no_enter = true,
            "--json" => {}
            id if rest.ids.len() < max_ids => rest.ids.push(id.to_string()),
            other => return Err(format!("unexpected argument `{other}`")),
        }
    }
    Ok(Some(rest))
}

/// The request line for `cli`, in the shape `ipc::control` reads.
fn build_request(cli: &Cli, request_id: &str) -> serde_json::Value {
    let mut request = match cli {
        Cli::Open { cwd, command, argv, title, focus, env, request_key, .. } => {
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
            if !env.is_empty() {
                let env: serde_json::Map<_, _> =
                    env.iter().map(|(k, v)| (k.clone(), v.clone().into())).collect();
                obj.insert("env".into(), env.into());
            }
            if let Some(key) = request_key {
                obj.insert("request_key".into(), key.clone().into());
            }
            req
        }
        Cli::Type { id, text, keys, .. } => serde_json::json!({
            "op": "term_type",
            "request_id": request_id,
            "id": id,
            "text": text,
            "keys": keys,
        }),
        Cli::SessionList { .. } => serde_json::json!({
            "op": "session_list",
            "request_id": request_id,
        }),
        Cli::PcList => serde_json::json!({
            "op": "pc_list",
            "request_id": request_id,
        }),
        Cli::Close { id, .. } => serde_json::json!({
            "op": "term_close",
            "request_id": request_id,
            "id": id,
        }),
        Cli::AppInfo { .. } => serde_json::json!({
            "op": "app_info",
            "request_id": request_id,
        }),
        Cli::Help => serde_json::Value::Null,
    };
    if let (Some(pc), Some(obj)) = (cli.pc(), request.as_object_mut()) {
        obj.insert("pc".into(), pc.into());
    }
    request
}

/// Whether the running dock knows the request fields in `needs`. If it lacks
/// one, returns the error reply to report in place of an answer.
fn check_supported(needs: &[&str]) -> Result<Option<serde_json::Value>, String> {
    if needs.is_empty() {
        return Ok(None);
    }
    let info = send(&build_request(&Cli::AppInfo { pc: None }, &mint_request_id()), REPLY_TIMEOUT)?;
    let known = info.pointer("/app/features").and_then(|f| f.as_array());
    let missing = needs.iter().find(|n| !known.is_some_and(|k| k.iter().any(|f| f == *n)));
    Ok(missing.map(|m| {
        serde_json::json!({"ok": false, "error": {
            "code": "unsupported",
            "message": format!("The running Claude Dock is too old for `{m}`. Upgrade it."),
        }})
    }))
}

/// Send one request and return its reply. The error string explains why the
/// dock could not be reached or did not answer.
fn send(request: &serde_json::Value, within: Duration) -> Result<serde_json::Value, String> {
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
    rx.recv_timeout(within)
        .map_err(|_| format!("Claude Dock did not answer within {} seconds", within.as_secs()))
}

/// Connect to the dock's pipe, retrying briefly while every instance is busy.
fn open_pipe() -> Result<std::fs::File, String> {
    let started = Instant::now();
    loop {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION);
        match options.open(PIPE_NAME) {
            Ok(pipe) => {
                pipe_owner::check(&pipe).map_err(|e| format!("could not connect to Claude Dock: {e}"))?;
                return Ok(pipe);
            }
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
    // Printed for a failure too: a PC that isn't reachable comes with the
    // sessions that were known last.
    if let (Cli::SessionList { .. }, Some(sessions)) = (cli, reply.get("sessions")) {
        let mut out = serde_json::json!({ "sessions": sessions });
        if let Some(pc) = reply.get("pc") {
            out["pc"] = pc.clone();
        }
        print_json(&out);
    }
    if reply.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        if let (Cli::Open { .. }, Some(terminal)) = (cli, reply.get("terminal")) {
            print_json(terminal);
        }
        if let (Cli::AppInfo { .. }, Some(app)) = (cli, reply.get("app")) {
            print_json(app);
        }
        if let (Cli::PcList, Some(pcs)) = (cli, reply.get("pcs")) {
            print_json(&serde_json::json!({ "pcs": pcs }));
        }
        return ExitCode::SUCCESS;
    }
    let code = reply.pointer("/error/code").and_then(|v| v.as_str()).unwrap_or("unknown");
    let message = reply
        .pointer("/error/message")
        .and_then(|v| v.as_str())
        .unwrap_or("Claude Dock rejected the request.");
    // A text can come from another PC. A control character in it could make the
    // caller's terminal do something.
    let line = format!("{message} ({code})").replace(char::is_control, " ");
    eprintln!("claude-dock-ctl: {line}");
    ExitCode::from(exit_code_for(code, cli.pc().is_some()))
}

/// Prints one JSON line without any control character. serde escapes only the
/// ones below U+0020, and the others can appear only inside a string.
fn print_json(value: &serde_json::Value) {
    println!("{}", escape_controls(&value.to_string()));
}

fn escape_controls(json: &str) -> String {
    json.chars()
        .map(|c| if c.is_control() { format!("\\u{:04x}", c as u32) } else { c.to_string() })
        .collect()
}

fn exit_code_for(error_code: &str, on_other_pc: bool) -> u8 {
    match error_code {
        "not_found" => EXIT_NOT_FOUND,
        "unreachable" => EXIT_UNREACHABLE,
        "no_answer" => EXIT_NO_ANSWER,
        // On this PC it is code 1, which callers from before `--pc` know.
        "spawn_failed" if on_other_pc => EXIT_REMOTE_START_FAILED,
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
        assert_eq!(parse_args(&args(&["app", "info"])).unwrap(), Cli::AppInfo { pc: None });
        assert!(parse_args(&args(&["app", "other"])).is_err());
        assert_eq!(
            build_request(&Cli::AppInfo { pc: None }, "r1"),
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
                env: vec![],
                request_key: None,
                pc: None,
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
                env: vec![],
                request_key: None,
                pc: None,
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
            &["session", "list", "x"],
            &["session", "list", "--pc"],
            &["pc", "list", "--pc", "a"],
            &["term", "type", "t1"],
            &["term", "type", "--text", "a"],
            &["term", "close", "t1", "--text", "a"],
            &["term", "open", "--cwd", "x", "--env", "CLAUDE_DOCK_TEST_UNSET"],
            &["term", "open", "--cwd", "x", "--env", "A=1", "--env", "A=2"],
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
            env: vec![],
            request_key: None,
            pc: None,
        };
        assert_eq!(
            build_request(&open, "r1"),
            serde_json::json!({"op": "term_open", "request_id": "r1", "cwd": "D:\\X", "focus": true, "argv": ["claude"]})
        );
        assert_eq!(
            build_request(&Cli::Close { id: "t1-0".into(), pc: None }, "r2"),
            serde_json::json!({"op": "term_close", "request_id": "r2", "id": "t1-0"})
        );
    }

    #[test]
    fn a_request_for_another_pc_names_it_and_needs_a_dock_that_knows_that() {
        let cli = parse_args(&args(&[
            "term", "open", "--pc", "desk", "--cwd", "E:/X", "--env", "A=b=c", "--request-key", "k1", "--", "claude", "--pc", "x",
        ]))
        .unwrap();
        assert_eq!(cli.needs(), ["pc", "env", "request_key"]);
        assert_eq!(
            build_request(&cli, "r1"),
            serde_json::json!({"op": "term_open", "request_id": "r1", "cwd": "E:/X", "focus": true, "pc": "desk",
                "argv": ["claude", "--pc", "x"], "env": {"A": "b=c"}, "request_key": "k1"})
        );
        let list = parse_args(&args(&["session", "list", "--json", "--pc", "desk"])).unwrap();
        assert_eq!(build_request(&list, "r2"), serde_json::json!({"op": "session_list", "request_id": "r2", "pc": "desk"}));
        assert!(parse_args(&args(&["session", "list"])).unwrap().needs().is_empty());
    }

    #[test]
    fn printed_json_has_no_control_characters_and_means_the_same() {
        let value = serde_json::json!({"a": "x\u{1b}]52;\u{9d}\u{7f}é"});
        let line = escape_controls(&value.to_string());
        assert!(!line.chars().any(char::is_control));
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), value);
    }

    #[test]
    fn a_variable_without_a_value_is_taken_from_the_environment() {
        let cli = parse_args(&args(&["term", "open", "--cwd", "x", "--env", "SystemRoot"])).unwrap();
        let Cli::Open { env, .. } = cli else { panic!("wrong command") };
        assert_eq!(env, [("SystemRoot".to_string(), std::env::var("SystemRoot").unwrap())]);
    }

    #[test]
    fn enter_follows_a_typed_text_unless_the_caller_decides() {
        let keys = |a: &[&str]| match parse_args(&args(a)).unwrap() {
            Cli::Type { keys, .. } => keys,
            other => panic!("wrong command: {other:?}"),
        };
        assert_eq!(keys(&["term", "type", "t1", "--text", "-hi"]), ["enter"]);
        assert!(keys(&["term", "type", "t1", "--text", "hi", "--no-enter"]).is_empty());
        assert_eq!(keys(&["term", "type", "t1", "--key", "down", "--key", "enter"]), ["down", "enter"]);
    }

    #[test]
    fn error_codes_map_to_exit_codes() {
        assert_eq!(exit_code_for("not_found", false), EXIT_NOT_FOUND);
        assert_eq!(exit_code_for("invalid_request", true), EXIT_REJECTED);
        assert_eq!(exit_code_for("spawn_failed", false), EXIT_REJECTED);
        assert_eq!(exit_code_for("spawn_failed", true), EXIT_REMOTE_START_FAILED);
        assert_eq!(exit_code_for("unreachable", true), EXIT_UNREACHABLE);
        assert_eq!(exit_code_for("no_answer", true), EXIT_NO_ANSWER);
        assert_eq!(exit_code_for("something_new", true), EXIT_REJECTED);
    }
}
