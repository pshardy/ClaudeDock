// The PTY host and the UI's side of it.
//
// Dock terminals run in a separate process, `claude-dock-pty-host.exe`, so they
// keep running while the UI process restarts or is upgraded. `proto`, `ring`
// and `dsr` are compiled into both programs. `server.rs` is compiled only into
// the host binary, and `client` and `fanout` only into the UI.

pub mod dsr;
pub mod proto;
pub mod ring;
pub mod client;
pub mod fanout;
