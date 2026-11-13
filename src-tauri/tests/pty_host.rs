// End-to-end test of claude-dock-pty-host.exe: a terminal keeps running while
// no UI is connected, and a UI that connects later gets its earlier output from
// the replay ring. This is the property that lets the release build be
// upgraded without interrupting its terminals.
//
// The test starts its own host on a private pipe name, so it never touches a
// host that a running dock started.

#![cfg(windows)]

use claudedock_lib::ptyhost::proto::{self, Frame, FromHost, ToHost};
use std::fs::{File, OpenOptions};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

fn start_host(pipe: &str, log: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_claude-dock-pty-host"))
        .args(["--pipe", pipe, "--idle-exit-ms", "1500", "--log"])
        .arg(log)
        .spawn()
        .expect("start the host")
}

fn connect(pipe: &str) -> File {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match OpenOptions::new().read(true).write(true).open(pipe) {
            Ok(f) => return f,
            Err(e) if Instant::now() < deadline => {
                let _ = e;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("could not connect to {pipe}: {e}"),
        }
    }
}

fn send(pipe: &mut File, msg: &ToHost) {
    proto::write_frame(pipe, &Frame::Json(serde_json::to_vec(msg).unwrap())).unwrap();
}

/// Reads frames until a JSON reply arrives, collecting terminal output on the
/// way.
fn reply(pipe: &mut File, output: &mut Vec<u8>) -> FromHost {
    loop {
        match proto::read_frame(pipe).unwrap() {
            Frame::Json(body) => return serde_json::from_slice(&body).unwrap(),
            Frame::Output { data, .. } => output.extend_from_slice(&data),
            Frame::Input { .. } => panic!("the host never sends input"),
        }
    }
}

fn hello(pipe: &mut File) {
    send(pipe, &ToHost::Hello { req: 1, protocol: proto::PROTOCOL });
    match reply(pipe, &mut Vec::new()) {
        FromHost::HelloOk { protocol, build, .. } => {
            assert_eq!(protocol, proto::PROTOCOL);
            assert_eq!(build, proto::BUILD_ID);
        }
        other => panic!("expected HelloOk, got {other:?}"),
    }
}

fn shell() -> &'static str {
    let path = std::env::var("PATH").unwrap_or_default();
    let has_pwsh = path
        .split(';')
        .any(|d| !d.trim().is_empty() && std::path::Path::new(d.trim()).join("pwsh.exe").is_file());
    if has_pwsh {
        "pwsh.exe"
    } else {
        "powershell.exe"
    }
}

#[test]
fn a_terminal_survives_the_ui_disconnecting_and_replays_on_reconnect() {
    let pipe = format!(r"\\.\pipe\claude-dock-test-pty-host-{}", std::process::id());
    let log = std::env::temp_dir().join(format!("claude-dock-pty-test-{}.log", std::process::id()));
    let mut host = start_host(&pipe, &log);

    // First UI: start a shell that prints a marker, then keeps running.
    let mut ui = connect(&pipe);
    hello(&mut ui);
    let env: Vec<(String, String)> = std::env::vars().collect();
    send(
        &mut ui,
        &ToHost::Spawn {
            req: 2,
            id: "t-test-1".into(),
            program: shell().into(),
            args: vec![
                "-NoLogo".into(),
                "-NoProfile".into(),
                "-Command".into(),
                "Write-Output ('marker' + '-from-host'); Start-Sleep 60".into(),
            ],
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
            env,
            rows: 30,
            cols: 120,
            meta: serde_json::json!({"title": "test"}),
        },
    );
    let shell_pid = match reply(&mut ui, &mut Vec::new()) {
        FromHost::Spawned { id, shell_pid, .. } => {
            assert_eq!(id, "t-test-1");
            shell_pid
        }
        other => panic!("expected Spawned, got {other:?}"),
    };

    // The UI goes away, as it does during an upgrade. Nobody answers the
    // shell's cursor query now except the host itself.
    drop(ui);
    std::thread::sleep(Duration::from_secs(4));

    // A new UI finds the terminal still alive, with its meta.
    let mut ui = connect(&pipe);
    hello(&mut ui);
    send(&mut ui, &ToHost::List { req: 3 });
    match reply(&mut ui, &mut Vec::new()) {
        FromHost::Listed { terminals, .. } => {
            assert_eq!(terminals.len(), 1);
            let t = &terminals[0];
            assert_eq!(t.shell_pid, shell_pid);
            assert!(t.alive, "the shell must still be running");
            assert_eq!(t.meta["title"], "test");
        }
        other => panic!("expected Listed, got {other:?}"),
    }

    // Subscribing replays what the shell printed while nobody was connected.
    send(&mut ui, &ToHost::Subscribe { req: 4, id: "t-test-1".into() });
    let mut output = Vec::new();
    match reply(&mut ui, &mut output) {
        FromHost::Subscribed { id, .. } => assert_eq!(id, "t-test-1"),
        other => panic!("expected Subscribed, got {other:?}"),
    }
    let text = String::from_utf8_lossy(&output);
    assert!(text.contains("marker-from-host"), "replay was: {text:?}");
    assert!(!text.contains("\x1b[6n"), "an answered cursor query must not be replayed");

    // Closing ends the terminal. With no terminals and no UI, the host exits.
    send(&mut ui, &ToHost::Close { req: 5, id: "t-test-1".into() });
    match reply(&mut ui, &mut Vec::new()) {
        FromHost::Closed { id, .. } => assert_eq!(id, "t-test-1"),
        other => panic!("expected Closed, got {other:?}"),
    }
    drop(ui);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = host.try_wait().unwrap() {
            assert!(status.success(), "host exited with {status}");
            break;
        }
        if Instant::now() > deadline {
            let _ = host.kill();
            panic!("the idle host did not exit");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = std::fs::remove_file(&log);
}

/// The numbers of every `n<digits>` token in terminal output, in order. A token
/// must start a word, so a cursor query such as `ESC[6n` followed by digits is
/// not taken for one.
fn numbers(out: &[u8]) -> Vec<u64> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < out.len() {
        let starts_word = i == 0 || !out[i - 1].is_ascii_alphanumeric();
        if out[i] == b'n' && starts_word {
            let digits: Vec<u8> = out[i + 1..].iter().take_while(|b| b.is_ascii_digit()).copied().collect();
            if !digits.is_empty() {
                found.push(String::from_utf8(digits.clone()).unwrap().parse().unwrap());
                i += 1 + digits.len();
                continue;
            }
        }
        i += 1;
    }
    found
}

/// How many times a number is not larger than the one before it.
fn repeats(nums: &[u64]) -> usize {
    nums.windows(2).filter(|w| w[1] <= w[0]).count()
}

/// A viewport that attaches again while output streams, as after a webview
/// reload, must see each line once. Output the host queued for the earlier
/// subscription can arrive after the new attach, and the replay ring repeats
/// it. `ReplayGate` is the dock's guard against that, and this runs it against
/// a real host under a flood of output.
#[test]
fn a_second_subscribe_while_output_floods_repeats_nothing_through_the_replay_gate() {
    use claudedock_lib::ptyhost::client::ReplayGate;
    let pipe = format!(r"\\.\pipe\claude-dock-test-pty-host-gate-{}", std::process::id());
    let log = std::env::temp_dir().join(format!("claude-dock-pty-test-gate-{}.log", std::process::id()));
    let mut host = start_host(&pipe, &log);
    let mut ui = connect(&pipe);
    hello(&mut ui);
    let id = "t-test-gate".to_string();
    send(
        &mut ui,
        &ToHost::Spawn {
            req: 2,
            id: id.clone(),
            program: shell().into(),
            args: vec![
                "-NoLogo".into(),
                "-NoProfile".into(),
                "-Command".into(),
                "$i=0; while ($true) { $i++; [Console]::Out.WriteLine('n' + $i) }".into(),
            ],
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
            env: std::env::vars().collect(),
            rows: 30,
            cols: 120,
            meta: serde_json::Value::Null,
        },
    );
    assert!(matches!(reply(&mut ui, &mut Vec::new()), FromHost::Spawned { .. }));

    // A hung host would block the reads below forever. Ending it after a
    // minute turns a hang into a failed read.
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let (done, pid) = (done.clone(), host.id());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(60));
            if !done.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = Command::new("taskkill").args(["/F", "/T", "/PID", &pid.to_string()]).output();
            }
        });
    }

    // A subscriber must answer the shell's cursor queries, as xterm.js does,
    // and this test does not. So let the shell boot while the host still
    // answers them itself, before anything subscribes.
    std::thread::sleep(Duration::from_secs(3));

    // The first viewport attaches and watches the flood for a while.
    send(&mut ui, &ToHost::Subscribe { req: 10, id: id.clone() });
    let until = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < until {
        let _ = proto::read_frame(&mut ui).unwrap();
    }

    // The viewport attaches again on the same connection, mid-flood.
    let mut gate = ReplayGate::waiting_for(11);
    send(&mut ui, &ToHost::Subscribe { req: 11, id: id.clone() });
    let mut delivered = Vec::new();
    let mut ungated = Vec::new();
    let mut subscribed_at: Option<Instant> = None;
    while subscribed_at.is_none_or(|t| t.elapsed() < Duration::from_millis(1000)) {
        match proto::read_frame(&mut ui).unwrap() {
            Frame::Output { data, .. } => {
                ungated.extend_from_slice(&data);
                if let Some(bytes) = gate.output(data) {
                    delivered.extend_from_slice(&bytes);
                }
            }
            Frame::Json(body) => {
                if let Ok(FromHost::Subscribed { req: 11, .. }) = serde_json::from_slice(&body) {
                    if let Some(ring) = gate.subscribed(11) {
                        delivered.extend_from_slice(&ring);
                    }
                    subscribed_at = Some(Instant::now());
                }
            }
            Frame::Input { .. } => {}
        }
    }

    send(&mut ui, &ToHost::Shutdown);
    drop(ui);
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the host did not exit after Shutdown");
        std::thread::sleep(Duration::from_millis(100));
    }
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_file(&log);

    let seen = numbers(&delivered);
    let without_gate = repeats(&numbers(&ungated));
    eprintln!(
        "delivered {} numbers ({}..{}); without the gate the stream would repeat {} time(s)",
        seen.len(),
        seen.first().unwrap_or(&0),
        seen.last().unwrap_or(&0),
        without_gate
    );
    assert!(seen.len() > 100, "too little output to test: {}", seen.len());
    assert_eq!(repeats(&seen), 0, "a line reached the viewport twice or out of order");
}

#[test]
fn shutdown_closes_every_terminal_and_exits() {
    let pipe = format!(r"\\.\pipe\claude-dock-test-pty-host-shutdown-{}", std::process::id());
    let log = std::env::temp_dir().join(format!("claude-dock-test-pty-host-shutdown-{}.log", std::process::id()));
    let mut host = start_host(&pipe, &log);
    let mut ui = connect(&pipe);
    hello(&mut ui);
    send(
        &mut ui,
        &ToHost::Spawn {
            req: 2,
            id: "t-test-2".into(),
            program: shell().into(),
            args: vec!["-NoLogo".into(), "-NoProfile".into(), "-Command".into(), "Start-Sleep 60".into()],
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
            env: std::env::vars().collect(),
            rows: 30,
            cols: 120,
            meta: serde_json::Value::Null,
        },
    );
    let shell_pid = match reply(&mut ui, &mut Vec::new()) {
        FromHost::Spawned { shell_pid, .. } => shell_pid,
        other => panic!("expected Spawned, got {other:?}"),
    };
    send(&mut ui, &ToHost::Shutdown);
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the host did not exit after Shutdown");
        std::thread::sleep(Duration::from_millis(100));
    }
    // The shell is gone too: opening it by pid fails, or it has exited.
    let out = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {shell_pid}"), "/NH"])
        .output()
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains(&shell_pid.to_string()),
        "shell {shell_pid} is still running"
    );
    let _ = std::fs::remove_file(&log);
}
