// claude-dock-pty-host.exe — owns Claude Dock's terminal shells, so they keep
// running while the UI process (claudedock.exe) restarts or is upgraded.
//
// The UI starts this program when it needs a terminal and no host with the
// same build id is running. The UI copies it out of the build folder first
// (see `ptyhost::client`), so a running host never locks a file that the next
// build has to overwrite. A host serves one named pipe, `proto::pipe_name` of
// its build id, and exits once it has held no terminals and had no connected
// UI for 10 seconds. The protocol and its compatibility rule are in
// `src/ptyhost/proto.rs`, and the server in `src/ptyhost/server.rs`.
//
// Like the other helpers in src/bin, this program is not linked against the
// Tauri lib. The shared files are included by path instead.
//
// Arguments:
//   --build-id            print the build id and exit (the UI checks it before
//                         copying the program)
//   --log <path>          append the host's log lines to this file
//   --idle-exit-ms <n>    exit after this long with no terminals and no UI
//                         (default 10000; tests use a shorter time)
//   --pipe <name>         serve this pipe instead of the build's own (tests
//                         only, so a test host never meets a real one)
//   --detach              start a copy of this program with the other
//                         arguments, then exit at once (see `detach`)

#![windows_subsystem = "windows"]

#[path = "../ptyhost/dsr.rs"]
#[allow(dead_code)]
mod dsr;
#[path = "../ptyhost/proto.rs"]
#[allow(dead_code)]
mod proto;
#[path = "../ptyhost/ring.rs"]
mod ring;
#[path = "../ptyhost/server.rs"]
mod server;

use std::time::Duration;

/// How long an empty host waits before it exits, when no argument says.
const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(10);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--build-id") {
        println!("{}", proto::BUILD_ID);
        return;
    }
    if args.iter().any(|a| a == "--detach") {
        let rest: Vec<&String> = args.iter().filter(|a| *a != "--detach").collect();
        std::process::exit(if detach(&rest) { 0 } else { 1 });
    }
    let value_of = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let log = server::Logger::open(value_of("--log").as_deref().map(std::path::Path::new));
    let idle_exit = value_of("--idle-exit-ms")
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_IDLE_EXIT);

    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            log.log(&format!("FATAL: cannot start the async runtime: {e}"));
            std::process::exit(1);
        }
    };
    let host = server::Host::new(log.clone());
    let pipe = value_of("--pipe").unwrap_or_else(|| proto::pipe_name(proto::BUILD_ID));
    match runtime.block_on(server::serve(host, pipe.clone(), idle_exit)) {
        Ok(()) => log.log("exit"),
        Err(e) => {
            // Usually another host with this build id already owns the pipe.
            log.log(&format!("cannot serve {pipe}: {e}"));
            std::process::exit(2);
        }
    }
    // Leaving `main` drops the runtime, which would wait for blocking tasks.
    // Every terminal is already closed or the host was idle, so exit at once.
    std::process::exit(0);
}

/// Starts the real host as a copy of this program, then lets the caller exit.
///
/// The UI starts the host through this step so that the host is not the UI's
/// child. Once this launcher exits, the host's parent process no longer
/// exists, so a tool that ends the UI together with its child processes, such
/// as `taskkill /T` or `tauri dev` restarting the app, leaves the host and its
/// shells running. The host also leaves the launcher's job object when that
/// job allows it. A job that forbids leaving keeps the host inside, and the
/// host then ends when that job is closed with kill-on-close set. A dock
/// started from Explorer, from the login Run entry or by a takeover runs in no
/// job, so this matters only for a dock started from inside another tool.
fn detach(args: &[&String]) -> bool {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let start = |flags: u32| {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(flags);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        cmd.spawn()
    };
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    // The log path is the value after `--log`, if any.
    let log = server::Logger::open(
        args.iter()
            .position(|a| *a == "--log")
            .and_then(|i| args.get(i + 1))
            .map(|p| std::path::Path::new(p.as_str())),
    );
    match start(base | CREATE_BREAKAWAY_FROM_JOB) {
        Ok(child) => {
            log.log(&format!("launcher: started host pid={} outside any job", child.id()));
            true
        }
        Err(e) => match start(base) {
            Ok(child) => {
                log.log(&format!(
                    "launcher: leaving the job was refused ({e}); started host pid={} inside it",
                    child.id()
                ));
                true
            }
            Err(e) => {
                log.log(&format!("launcher: cannot start the host: {e}"));
                false
            }
        },
    }
}
