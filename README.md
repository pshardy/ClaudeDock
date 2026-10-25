# Tauri + React + Typescript

## Terminal control API

Scripts and Claude sessions can open and close Claude Dock terminals through `claude-dock-ctl.exe`, which is built beside `claudedock.exe`, or through a JSON protocol on the named pipe `\\.\pipe\claude-dock`. The reference is [docs/terminal-api.md](docs/terminal-api.md). Run `claude-dock-ctl --help` for a summary.

This template should help get you started developing with Tauri, React and Typescript in Vite.

## Recommended IDE Setup

- [VS Code](https://code.visualstudio.com/) + [Tauri](https://marketplace.visualstudio.com/items?itemName=tauri-apps.tauri-vscode) + [rust-analyzer](https://marketplace.visualstudio.com/items?itemName=rust-lang.rust-analyzer)
