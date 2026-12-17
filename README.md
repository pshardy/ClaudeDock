# Claude Dock

Claude Dock is a small Windows panel that shows every Claude Code session on your machine and what each one is doing. It can also run Claude in terminals that open beside the panel.

![Claude Dock: the session list on the left and an embedded terminal on the right](docs/images/ClaudeDockImage.png)

## What it does

- Lists your Claude Code sessions, grouped by project. Each one shows whether it is working, idle or waiting for you.
- Counts how many sessions need your attention, and can send a Windows notification when one does.
- Opens Claude in embedded terminals beside the panel. These terminals keep running when the dock is upgraded.
- Shows your weekly plan usage and when it resets.
- Shows the images and videos a session produces, and can open a session's plan in its own window for review.
- Lives in the system tray. The panel can stay on top of other windows, or not.

To open a Claude terminal in a folder, drag the + button beside Terminals onto that folder in File Explorer. You can also drag a folder from Explorer and drop it anywhere on the dock.

![Dragging the + button onto a folder in File Explorer opens a Claude terminal in that folder](docs/images/ClaudeDockNewTerminal.gif)

The first time it runs, Claude Dock asks before it adds its hooks to your Claude Code `settings.json`. It backs up that file before changing it.

## Requirements

- Windows 10 or 11
- [Claude Code](https://claude.com/claude-code)
- To build it: [Rust](https://rustup.rs/), [Node.js](https://nodejs.org/) and [pnpm](https://pnpm.io/)

## Build and run

1. Run `pnpm install` once.
2. Run `build-and-run.bat` to build the release version and start it. Run it again later to upgrade a running dock in place.
3. For development, run `dev.bat` instead. It starts a debug build that can run beside the release build.

## Scripting

Scripts and Claude sessions can open and close dock terminals with `claude-dock-ctl.exe`, or through the named pipe `\\.\pipe\claude-dock`. See [docs/terminal-api.md](docs/terminal-api.md), or run `claude-dock-ctl --help`.
