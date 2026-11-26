# Claude Dock

Claude Dock is a Windows desktop panel, built with Tauri, React and TypeScript, that lists the Claude Code sessions running anywhere on the machine and hosts embedded terminals for them.

## Terminal control API

Scripts and Claude sessions can open and close Claude Dock terminals through `claude-dock-ctl.exe`, which is built beside `claudedock.exe`, or through a JSON protocol on the named pipe `\\.\pipe\claude-dock`. The reference is [docs/terminal-api.md](docs/terminal-api.md). Run `claude-dock-ctl --help` for a summary.

## Building and running

- `dev.bat` builds every binary in debug mode and starts `pnpm tauri dev`. It also opens a window that shows the watcher log. A debug build uses the identifier `com.claudedock.devbuild`, so it can run beside the release build.
- `build-and-run.bat` builds the release version and replaces the running dock with it. The dock's terminals keep running, because their shells live in the separate `claude-dock-pty-host` process. `scripts/upgrade-release.ps1` does the work and documents each step.
