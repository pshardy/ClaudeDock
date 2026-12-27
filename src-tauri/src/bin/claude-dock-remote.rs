// claude-dock-remote.exe — connects a dock on another PC to the dock on this
// one. The other dock starts it here, normally with
// `ssh <this PC> claude-dock-remote`.
//
// It writes `MAGIC`, then passes bytes unchanged between its standard input and
// output and the dock's named pipe for other docks, until either side ends. It
// does not know the messages (see `remote::proto`). The dock on this PC must
// already run, with the setting `remoteAccess` on.
//
// It never starts a dock or a terminal. An SSH sign-in on Windows can have
// administrator rights and has no desktop, and Windows ends its processes with
// the connection. The dock in the user's desktop session starts the terminals,
// so they have the user's normal rights and keep running.
//
// Arguments:
//   --pipe <name>   connect to this pipe instead (tests and debug builds)
//
// Exit codes: 0 when the connection ended, 2 when no dock answers on the pipe,
// 64 for a wrong command line. The reason is on standard error.
//
// It can run with administrator rights, so everything typed on the other PC must
// not reach a pipe that another user's program made. `pipe_owner` checks that.
//
// Like the other helpers in src/bin, this program is not linked against the
// Tauri lib. It repeats the pipe name and `MAGIC`.

#[path = "../pipe_owner.rs"]
mod pipe_owner;

use std::io::{Read, Write};
use std::process::exit;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::sync::mpsc;

/// Keep in step with `remote::server::pipe_name`.
#[cfg(not(debug_assertions))]
const PIPE_NAME: &str = r"\\.\pipe\claude-dock-remote";
#[cfg(debug_assertions)]
const PIPE_NAME: &str = r"\\.\pipe\claude-dock-dev-remote";

/// Keep in step with `remote::proto::MAGIC`.
const MAGIC: &[u8] = b"\nCLAUDE-DOCK-REMOTE\n";

/// Windows' ERROR_PIPE_BUSY: every instance of the pipe is serving a client.
const ERROR_PIPE_BUSY: i32 = 231;

/// How many pieces of up to 64 KB wait on their way through. A full queue slows
/// the sender down, so a slow connection never fills the memory here.
const QUEUE: usize = 4;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pipe = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => PIPE_NAME.to_string(),
        ["--pipe", name] => name.to_string(),
        _ => {
            eprintln!("usage: claude-dock-remote [--pipe <name>]");
            exit(64);
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start the async runtime");
    runtime.block_on(async {
        match open(&pipe).await {
            Ok(client) => pass(client).await,
            Err(e) => {
                // The user reads this on the other PC, so it names this one.
                let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "that PC".to_string());
                eprintln!("Claude Dock isn't running on {name}, or it doesn't allow other PCs to connect ({e}).");
                exit(2);
            }
        }
    });
    end();
}

/// Ends the program at once with exit code 0. A thread may still wait for
/// standard input. `std::process::exit` can then hang, because the C runtime's
/// clean-up touches that handle, and Windows makes it wait for the read.
fn end() -> ! {
    use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    // SAFETY: the pseudo-handle of this process is always valid.
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), 0);
    }
    exit(0);
}

async fn open(pipe: &str) -> std::io::Result<NamedPipeClient> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match ClientOptions::new().open(pipe) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(client) => return pipe_owner::check(&client).map(|()| client),
            Err(e) => return Err(e),
        }
    }
}

/// Passes bytes both ways until one side ends. Standard input and output block,
/// so each has a thread of its own.
async fn pass(client: NamedPipeClient) {
    let (mut from_pipe, mut to_pipe) = tokio::io::split(client);
    let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(QUEUE);
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(QUEUE);

    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 || in_tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let writer = std::thread::spawn(move || {
        let mut stdout = std::io::stdout().lock();
        let mut write = |bytes: &[u8]| stdout.write_all(bytes).and_then(|()| stdout.flush());
        if write(MAGIC).is_err() {
            return;
        }
        while let Some(bytes) = out_rx.blocking_recv() {
            if write(&bytes).is_err() {
                break;
            }
        }
    });

    let inward = async {
        while let Some(bytes) = in_rx.recv().await {
            if to_pipe.write_all(&bytes).await.is_err() {
                break;
            }
        }
    };
    let outward = async move {
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n) = from_pipe.read(&mut buf).await {
            if n == 0 || out_tx.send(buf[..n].to_vec()).await.is_err() {
                break;
            }
        }
        // Dropping `out_tx` here lets the writer send what is left and end.
    };
    tokio::select! {
        () = inward => {}
        () = outward => {
            // The other side may not take the rest any more. Don't stay for it.
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(5));
                end();
            });
            let _ = writer.join();
        }
    }
}
