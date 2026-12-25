# <img src="src-tauri/icons/icon.svg" alt="" width="40" align="top"> Claude Dock

Claude Dock is a small Windows panel that shows every Claude Code session on your machine and what each one is doing. It can also run Claude in terminals that open beside the panel.

![Claude Dock: the session list on the left and an embedded terminal on the right](docs/images/ClaudeDockImage.png)

## What it does

- Lists your Claude Code sessions, grouped by project. Each one shows whether it is working, idle or waiting for you. Sessions in git worktrees are listed under their main repo.
- Brings a session's window to the front when you click it.
- Counts how many sessions need your attention, and can send a Windows notification when one does.
- Opens Claude in embedded terminals beside the panel. These terminals keep running when the dock is upgraded.
- Shows your 5-hour and weekly plan usage, and when each resets. The weekly Fable limit appears once you have used some of it.
- Shows the images and videos a session produces, and can open a session's plan in its own window for review.
- Lives in the system tray. The panel can stay on top of other windows, or not.

To open a Claude terminal in a folder, drag the + button beside Terminals onto that folder in File Explorer. You can also drag a folder from Explorer and drop it anywhere on the dock.

![Dragging the + button onto a folder in File Explorer opens a Claude terminal in that folder](docs/images/ClaudeDockNewTerminal.gif)

## Where it finds sessions

Claude Dock lists every Claude Code session that runs on Windows, wherever it was started. Sessions inside WSL are not listed. It has been tested with:

- Claude in a terminal, including Windows Terminal and the dock's own terminals
- the Claude Code extension for VS Code
- Claude in JetBrains Rider's built-in terminal

Clicking a session brings its IDE window or dock terminal to the front. The dock also recognizes Cursor, Windsurf, IntelliJ IDEA, WebStorm, PyCharm, CLion, GoLand, PhpStorm and RubyMine, so clicking should work there too, but those are untested. Sessions in any other program are listed, but clicking them does nothing. That includes Windows Terminal, because it doesn't say which window or tab runs which program.

The arrows beside the dock's title go back and forward through the sessions you visited. The back and forward buttons of a mouse do the same while the pointer is over the dock or its terminal window. A session leaves this history when it closes.

Some tools run Claude Code in the background through the TypeScript Agent SDK, for example Rider's AI Assistant. The dock hides those sessions by default. To show them, turn off **Hide SDK sessions** in Settings.

## Changes to your Claude Code settings

The first time it runs, Claude Dock asks before it adds its hooks to your Claude Code `settings.json`. Each time it changes that file, it first copies it to `settings.json.bak`. You can run the install again later from the tray menu.

The hooks are how the dock learns what each session is doing. One of them, on plan approval, lets you approve a plan from the dock's plan window.

The usage numbers come from Claude Code's status line, so the dock also sets `statusLine` to its own helper. If you already have a status line of your own, the dock leaves it alone, and the usage display stays empty. The Fable limit isn't in the status line. The dock asks Claude Code for it in the background, at most every 5 minutes while you work, and this uses none of your plan.

To remove Claude Dock from Claude Code, open the dock's Settings and click **Remove** under **Claude Code**. This removes the dock's hooks and its status line, and keeps everything else in the file. The dock doesn't offer to install them again when it starts, but you can do that from the tray menu.

If you have already deleted the dock, remove its entries by hand:

1. Open `~/.claude/settings.json`, or `settings.json` in `CLAUDE_CONFIG_DIR` if you set that variable.
2. Under `hooks`, delete each hook whose command contains `claude-dock-hook`. Then delete any group or event that is now empty.
3. Delete the `statusLine` entry if its command contains `claude-dock-hook`.

Don't restore `settings.json.bak` for this. It holds the file as it was before the dock's most recent change, not before its first one.

## Requirements

- Windows 10 or 11
- [Claude Code](https://claude.com/claude-code)
- To build it: [Rust](https://rustup.rs/) 1.88 or later, [Node.js](https://nodejs.org/) 20.19 or later in version 20, or 22.12 or later, and [pnpm](https://pnpm.io/) 10

## Build and run

Run `build-and-run.bat` to build the release version and start it. It installs the Node packages it needs first. Run it again later to upgrade a running dock in place.

For development, run `dev.bat` instead. It starts a debug build that can run beside the release build.

## Scripting

Scripts and Claude sessions can open and close dock terminals with `claude-dock-ctl.exe`, or through the named pipe `\\.\pipe\claude-dock`. See [docs/terminal-api.md](docs/terminal-api.md), or run `claude-dock-ctl --help`.

## License

Claude Dock is released under the [MIT License](LICENSE).
