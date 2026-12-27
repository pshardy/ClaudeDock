// The weekly limit that applies only to Fable models.
//
// The status line, which supplies the 5-hour and weekly windows, has no
// per-model window. Claude Code does return one for the `get_usage` control
// request, which the Agent SDK uses. This module starts `claude -p`, sends that
// one request on stdin and reads the answer from stdout. No prompt is sent, so
// no model runs and no quota is spent. One request takes about a second.
// Checked on claude 2.1.353.
//
// Claude Code answers from its own saved copy when that copy is less than about
// a minute old, so a reading can be that much older than its `ts`.
//
// Claude Code describes the `get_usage` reply as experimental. If its shape
// changes, the request fails here with a log line, and the panel keeps its last
// Fable reading, dimmed, until that reading's window resets.

use crate::logging;
use crate::watcher::{FableUsage, RateWindow, WatcherMsg, WatcherTx};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Runtime};

/// The shortest time between two requests made because sessions are active. A
/// press of the refresh button does not wait for it.
const MIN_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// How long one request may take, including Claude Code's startup.
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// How long `claude` may take to exit after its stdin closes, before it is killed.
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    /// A session reported usage, so the Fable reading may have moved.
    Activity,
    /// The user pressed refresh.
    Now,
}

/// Asks the worker thread for a Fable reading. Each reading reaches the watcher
/// actor as `WatcherMsg::Fable`. The calls return at once.
#[derive(Clone)]
pub struct FableProbe(Sender<Ask>);

impl FableProbe {
    /// Start the worker thread. It ends when every `FableProbe` is dropped.
    pub fn start<R: Runtime>(app: &AppHandle<R>, watcher: WatcherTx) -> FableProbe {
        let (tx, rx) = channel();
        let app = app.clone();
        std::thread::spawn(move || run(&rx, MIN_INTERVAL, || read_and_send(&app, &watcher)));
        FableProbe(tx)
    }

    /// Request a reading because a session reported usage. It is taken once
    /// `MIN_INTERVAL` has passed since the last one.
    pub fn note_activity(&self) {
        let _ = self.0.send(Ask::Activity);
    }

    /// Request a reading now.
    pub fn refresh_now(&self) {
        let _ = self.0.send(Ask::Now);
    }
}

/// The worker loop. Requests that arrive while it waits are merged into one
/// reading. A request that arrives during `read` stays queued and leads to
/// another reading, so activity just after a reading is not missed.
fn run(rx: &Receiver<Ask>, min_interval: Duration, mut read: impl FnMut()) {
    let mut last: Option<Instant> = None;
    while let Ok(mut ask) = rx.recv() {
        while ask == Ask::Activity {
            let wait = last.map_or(Duration::ZERO, |t| min_interval.saturating_sub(t.elapsed()));
            match rx.recv_timeout(wait) {
                Ok(next) => ask = next,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        while rx.try_recv().is_ok() {}
        last = Some(Instant::now());
        read();
    }
}

fn read_and_send<R: Runtime>(app: &AppHandle<R>, watcher: &WatcherTx) {
    match super::refresh_dir(app).and_then(|dir| request_usage(&dir)) {
        Ok(window) => {
            let reading = window.map(|window| FableUsage { window, ts: super::now_ms() });
            let _ = watcher.send(WatcherMsg::Fable(reading));
        }
        Err(e) => logging::log(&format!("FABLE   no reading: {e}")),
    }
}

/// Run `claude` in `cwd`, send it one `get_usage` request and return the Fable
/// window from the reply. `None` means the account has no Fable limit.
///
/// `cwd` must be a hidden refresh folder (see `hidden_roots`), so the watcher
/// leaves this short session out of the session list.
fn request_usage(cwd: &Path) -> Result<Option<RateWindow>, String> {
    std::fs::create_dir_all(cwd).map_err(|e| format!("couldn't create {}: {e}", cwd.display()))?;
    let mut child = command(cwd)?
        .spawn()
        .map_err(|e| format!("couldn't start claude: {e}"))?;
    let result = exchange(&mut child);
    // `exchange` closed stdin, which tells claude to exit.
    let start = Instant::now();
    while matches!(child.try_wait(), Ok(None)) {
        if start.elapsed() >= EXIT_TIMEOUT {
            kill_tree(&mut child);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    result
}

/// Kill `child` and every process it started. An npm install runs as `cmd.exe`
/// with the real claude below it, and `Child::kill` ends only `cmd.exe`.
pub(crate) fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let _ = no_window(Command::new("taskkill").args(["/T", "/F", "/PID", &child.id().to_string()]))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Keep a console program from opening a window.
fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn command(cwd: &Path) -> Result<Command, String> {
    let mut cmd = Command::new(find_claude().ok_or("claude is not on the PATH")?);
    cmd.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json"])
        // `stream-json` output requires --verbose in print mode.
        .args(["--verbose", "--no-session-persistence"])
        // Load no settings files and no MCP servers. The request needs neither,
        // and the user's hooks should not run for it. This also skips the `env`
        // block of the user's settings.json, so the request fails for someone
        // who sets a required proxy only there, and they get no Fable row.
        .args(["--strict-mcp-config", "--setting-sources", ""])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for var in crate::term::PARENT_SESSION_VARS {
        cmd.env_remove(var);
    }
    no_window(&mut cmd);
    Ok(cmd)
}

fn find_claude() -> Option<PathBuf> {
    find_claude_in(&std::env::var("PATH").ok()?)
}

/// The first claude in `path_var`, in PATH order, so it is the one a shell would
/// run. The native install is `claude.exe`. An npm install is `claude.cmd`.
fn find_claude_in(path_var: &str) -> Option<PathBuf> {
    path_var.split(';').find_map(|dir| {
        ["claude.exe", "claude.cmd"]
            .iter()
            .find_map(|name| crate::term::find_in_path(dir, name))
    })
}

/// Send the request and wait for its reply. Stdin stays open until the reply
/// arrives or the wait ends, because claude exits when it closes.
fn exchange(child: &mut Child) -> Result<Option<RateWindow>, String> {
    const REQUEST: &str = concat!(
        r#"{"type":"control_request","request_id":"claudedock-usage","#,
        r#""request":{"subtype":"get_usage","skip_behaviors":true}}"#,
        "\n"
    );
    let mut stdin = child.stdin.take().ok_or("claude has no stdin")?;
    let stdout = child.stdout.take().ok_or("claude has no stdout")?;
    stdin
        .write_all(REQUEST.as_bytes())
        .and_then(|()| stdin.flush())
        .map_err(|e| format!("couldn't write the request: {e}"))?;

    // A pipe read has no timeout, so the read runs on its own thread. That
    // thread ends when claude exits and the pipe closes.
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let reply = BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
            .find(|v| v["type"] == "control_response");
        let _ = tx.send(reply);
    });
    match rx.recv_timeout(REPLY_TIMEOUT) {
        Ok(Some(reply)) => parse_reply(&reply),
        Ok(None) => Err("claude exited without a reply".into()),
        Err(_) => Err(format!("no reply within {REPLY_TIMEOUT:?}")),
    }
}

/// Read the Fable window from a `get_usage` reply. `Ok(None)` means the reply
/// lists the per-model limits and Fable is not one of them. A reply without
/// that list is an error, because it says nothing about the Fable limit.
///
/// `utilization` is the whole percent that `/usage` shows. Claude Code rounds it
/// up, so it is above 0 as soon as any of the limit is used.
fn parse_reply(reply: &Value) -> Result<Option<RateWindow>, String> {
    let response = &reply["response"];
    if response["subtype"] != "success" {
        return Err(format!("claude refused the request: {}", response["error"]));
    }
    let models = response["response"]["rate_limits"]["model_scoped"]
        .as_array()
        .ok_or("the reply has no per-model limits")?;
    let Some(fable) = models.iter().find(|m| {
        m["display_name"]
            .as_str()
            .is_some_and(|name| name.to_lowercase().starts_with("fable"))
    }) else {
        return Ok(None);
    };
    Ok(Some(RateWindow {
        used_percentage: fable["utilization"]
            .as_f64()
            .ok_or("the Fable limit has no percentage")?,
        resets_at: fable["resets_at"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.timestamp()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reply(rate_limits: Value) -> Value {
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "claudedock-usage",
                "response": { "rate_limits_available": true, "rate_limits": rate_limits }
            }
        })
    }

    #[test]
    fn parse_reply_reads_the_fable_window() {
        // The shape claude 2.1.353 returned.
        let r = reply(json!({
            "seven_day": { "utilization": 42, "resets_at": "2026-12-23T08:00:00+00:00" },
            "model_scoped": [{
                "display_name": "Fable",
                "utilization": 5,
                "utilization_precise": 4.4,
                "resets_at": "2026-12-23T08:00:00+00:00"
            }]
        }));
        let w = parse_reply(&r).unwrap().expect("a Fable window");
        assert_eq!(w.used_percentage, 5.0);
        assert_eq!(w.resets_at, Some(1_798_012_800));
    }

    #[test]
    fn parse_reply_tells_no_fable_limit_from_an_unusable_reply() {
        let other = json!([{ "display_name": "Sonnet", "utilization": 9, "resets_at": null }]);
        assert_eq!(parse_reply(&reply(json!({ "model_scoped": other }))), Ok(None));
        assert_eq!(parse_reply(&reply(json!({ "model_scoped": [] }))), Ok(None));
        // Claude Code sends null when it could not fetch the limits.
        assert!(parse_reply(&reply(Value::Null)).is_err());
        assert!(parse_reply(&reply(json!({ "seven_day": null }))).is_err());
        let refused = json!({ "response": { "subtype": "error", "error": "unknown request" } });
        assert!(parse_reply(&refused).is_err());
    }

    /// Runs the worker loop on queued requests until the channel closes, and
    /// returns how many readings it took.
    fn readings(asks: &[Ask], min_interval: Duration) -> usize {
        let (tx, rx) = channel();
        for ask in asks {
            tx.send(*ask).unwrap();
        }
        let mut tx = Some(tx);
        let mut count = 0;
        run(&rx, min_interval, || {
            count += 1;
            // One more report arrives during the first reading, then the app exits.
            if let Some(tx) = tx.take() {
                tx.send(Ask::Activity).unwrap();
            }
        });
        count
    }

    #[test]
    fn worker_merges_requests_and_spaces_out_activity() {
        // The first reading covers all queued requests. The report that arrived
        // during it must wait, and the app exits before the wait ends.
        let hour = Duration::from_secs(3600);
        assert_eq!(readings(&[Ask::Activity, Ask::Activity, Ask::Now], hour), 1);
        assert_eq!(readings(&[Ask::Now], hour), 1);
    }

    #[test]
    fn find_claude_follows_path_order() {
        let root = std::env::temp_dir().join(format!("claudedock-path-{}", std::process::id()));
        let (npm, native) = (root.join("npm"), root.join("native"));
        for (dir, name) in [(&npm, "claude.cmd"), (&native, "claude.exe")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(name), "").unwrap();
        }
        let path = |a: &Path, b: &Path| format!("{};{}", a.display(), b.display());
        let npm_first = find_claude_in(&path(&npm, &native));
        let native_first = find_claude_in(&path(&native, &npm));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(npm_first, Some(npm.join("claude.cmd")));
        assert_eq!(native_first, Some(native.join("claude.exe")));
    }

    /// Starts the installed `claude` and checks that it still answers. Run it by
    /// hand after a Claude Code update: `cargo test --lib live_request -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a signed-in claude on the PATH"]
    fn live_request_returns_a_reading() {
        // A hidden refresh folder, so a running dock does not list the session.
        let dir = PathBuf::from(std::env::var("APPDATA").unwrap())
            .join("com.claudedock.dev")
            .join(crate::devbuild::REFRESH_DIR);
        let start = Instant::now();
        let result = request_usage(&dir);
        println!("{result:?} in {:?}", start.elapsed());
        assert!(result.is_ok());
    }
}
