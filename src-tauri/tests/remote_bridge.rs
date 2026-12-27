// End-to-end tests of claude-dock-remote.exe, the program that connects a dock
// on another PC to the dock on this one. The test plays both docks: it serves
// the pipe and uses the program's standard input and output, as ssh does.

#![cfg(windows)]

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::ServerOptions;

const MAGIC: &[u8] = b"\nCLAUDE-DOCK-REMOTE\n";
const SIZE: usize = 4 * 1024 * 1024;

fn start(pipe: &str) -> Child {
    Command::new(env!("CARGO_BIN_EXE_claude-dock-remote"))
        .args(["--pipe", pipe])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the bridge")
}

fn pipe_name(test: &str) -> String {
    format!(r"\\.\pipe\claude-dock-test-remote-{test}-{}", std::process::id())
}

/// Every byte value, in an order that never lines up with a buffer size.
fn pattern(seed: usize) -> Vec<u8> {
    (0..SIZE).map(|i| ((i * 31 + i / 251 + seed) % 256) as u8).collect()
}

/// Bytes are not changed, lost or reordered in either direction, with both
/// directions busy at once.
#[test]
fn four_megabytes_pass_unchanged_both_ways() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let name = pipe_name("bytes");
        let server = ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
        let mut bridge = start(&name);
        let mut stdin = bridge.stdin.take().unwrap();
        let mut stdout = bridge.stdout.take().unwrap();
        server.connect().await.unwrap();
        let (mut rd, mut wr) = tokio::io::split(server);

        let feed = std::thread::spawn(move || {
            stdin.write_all(&pattern(1)).unwrap();
            stdin
        });
        let collect = std::thread::spawn(move || {
            let mut got = vec![0u8; MAGIC.len() + SIZE];
            stdout.read_exact(&mut got).unwrap();
            got
        });
        let mut inward = vec![0u8; SIZE];
        let outgoing = pattern(2);
        let both = async { tokio::join!(rd.read_exact(&mut inward), wr.write_all(&outgoing)) };
        let (read, wrote) = tokio::time::timeout(Duration::from_secs(30), both).await.expect("the bridge hangs");
        read.unwrap();
        wrote.unwrap();
        let got = collect.join().unwrap();
        assert!(got.starts_with(MAGIC));
        assert!(got[MAGIC.len()..] == pattern(2)[..], "output changed on its way");
        assert!(inward == pattern(1), "input changed on its way");

        // The other PC goes away, so the bridge ends.
        drop(feed.join().unwrap());
        let ended = tokio::task::spawn_blocking(move || bridge.wait().unwrap());
        let status = tokio::time::timeout(Duration::from_secs(10), ended).await.expect("still runs").unwrap();
        assert!(status.success());
    });
}

/// The bridge also ends when the dock does, although its input stays open.
#[test]
fn the_bridge_ends_with_the_dock() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let name = pipe_name("end");
        let server = ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
        let mut bridge = start(&name);
        let stdin = bridge.stdin.take().unwrap();
        let mut stdout = bridge.stdout.take().unwrap();
        server.connect().await.unwrap();
        drop(server);
        let ended = tokio::task::spawn_blocking(move || {
            let mut rest = Vec::new();
            stdout.read_to_end(&mut rest).unwrap();
            (rest, bridge.wait().unwrap())
        });
        let Ok(ended) = tokio::time::timeout(Duration::from_secs(10), ended).await else {
            // Closing its input lets it end, so the test does not hang too.
            drop(stdin);
            panic!("the bridge still runs");
        };
        let (rest, status) = ended.unwrap();
        assert_eq!(rest, MAGIC);
        assert!(status.success());
    });
}

#[test]
fn without_a_dock_it_says_so_and_fails() {
    let out = start(&pipe_name("none")).wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty(), "no MAGIC without a dock");
    assert!(String::from_utf8_lossy(&out.stderr).contains("isn't running"));
}
