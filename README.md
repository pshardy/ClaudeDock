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
- Shows and controls the Claude sessions of your other PCs too, if you set them up. See [Sessions on other PCs](#sessions-on-other-pcs).
- Lives in the system tray, and can start there without showing the panel. The panel can stay on top of other windows, or not.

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

## Sessions on other PCs

One dock can show the sessions of your other Windows PCs. They appear in the same list as local sessions. When you click one, its terminal opens beside the dock with the conversation so far, and you can type into it.

### How it works

Each PC runs its own Claude Dock, which looks after the sessions on that PC. Your dock connects to the others over SSH. It opens no network port of its own, and SSH does the sign-in, so the dock stores no key or password.

The sessions keep running on their own PC. If the connection drops or you close your dock, nothing happens to them. The dock doesn't save anything of a remote conversation on your PC. It only shows it while you're connected.

### Set it up

On each PC that you want to reach:

1. Install Claude Dock with `build-and-run.bat`, and turn on **Start at login** in its Settings. The dock runs in your desktop session, so you must be signed in to Windows there. If nobody uses the dock at that PC, turn on **Start in the tray** as well. A hidden panel shows no animation and doesn't measure how busy the PCs are.
2. In Settings, under **Other PCs**, turn on **Let other PCs connect**. It is off by default.
3. Set up the OpenSSH server of Windows, and allow your SSH key to sign in as the same Windows user that runs the dock. If that user is an administrator, limit the key as described below.

On the PC that you work at:

1. Check that `ssh user@pc` signs in without asking for a password. The first time, SSH also asks you to confirm the other PC's key.
2. In Settings, under **Other PCs**, enter a name and that same `user@pc`, and click **Add**. A name from your SSH configuration works too.

Anyone who can sign in to a PC over SSH as you can then type into its dock terminals, so keep your SSH key safe.

#### Limit the key

Windows gives an administrator's SSH sign-in full administrator rights, without asking. The dock doesn't need them. A key that can only start the dock's connection program is safer in two ways: a stolen key gives no administrator shell, and a harmful program on the other PC can't use the dock's sign-in to become an administrator.

1. Make a key that only the dock uses, for example with `ssh-keygen -t ed25519 -f %USERPROFILE%\.ssh\claude_dock`. Name it in `%USERPROFILE%\.ssh\config`, so that `ssh` uses it for that PC:

   ```
   Host desk
       HostName desk.local
       User me
       IdentityFile ~/.ssh/claude_dock
       IdentitiesOnly yes
   ```

2. On the other PC, copy `%LOCALAPPDATA%\ClaudeDock\bin\claude-dock-remote.exe` as an administrator to `C:\Program Files\ClaudeDock`. Only administrators can change files there.
3. In `C:\ProgramData\ssh\administrators_authorized_keys` on the other PC, put this in front of the key, on the same line. Change the addresses to those of your network:

   ```
   from="192.168.1.0/24",restrict,command="C:\PROGRA~1\ClaudeDock\claude-dock-remote.exe"
   ```

4. In the dock's Settings, add the PC with the name from step 1, such as `desk`.

`ssh desk` then gives no shell any more. It starts only the connection program. Copy that program again after an upgrade of the dock on that PC. An older copy keeps working as long as the dock doesn't report a problem with the connection.

### Use it

- Each PC has a line below the plan usage. A click on its name shows how busy the PC is (measured only while you can see it and use this PC), with one bar for each graphics card, and the jobs that run there. Its filter button shows only the sessions that run on that PC or have a job there, and a second click shows all of them again. Its + button opens a new terminal there, in a folder where Claude Code was used before.
- A remote session has the PC's name and a colored edge, and its terminal has a line in the same color on top. The color comes from the PC's name, so it is always the same. You can pick another one in Settings.
- Sessions of the same repository are grouped together, whichever PC they run on. The dock compares the repository name at the end of the address of the remote `origin`, or the folder's name if there is no `origin`. A heading names the PC when all its sessions run on one other PC, and shows an icon with two screens when they run on several.
- You can rename, mute, close and resume remote sessions as usual. Sessions outside a dock terminal, for example in VS Code, are listed, but you can't open them from another PC.
- While your dock is connected, it shows the notifications for the other PC, and the dock there stays silent. These notifications name only the PC, because Windows keeps them in its notification center.
- While your dock shows a terminal of the other PC, its plans are answered in the terminal and not in the plan window.
- A terminal has one size. The PC where you last clicked or typed in it decides that size, and the other one shows it with empty borders.

### Jobs

If you use a tool that runs tests, builds or other long work in a queue, it can tell the dock about its jobs. It writes a small file on the PC where the jobs run, and the dock there passes it on. The dock doesn't start, stop or change jobs. [docs/job-files.md](docs/job-files.md) describes the file.

- The details of a PC list the jobs that run or wait, who asked for each one, and the failed ones with the reason.
- A session that asked for a job on another PC shows it on a line of its own.
- You get one notification when jobs on another PC fail, and one when that PC stops answering before its jobs are finished. A muted session's failed job gives none.
- Point at "1 failed" to see which job failed and why, and click it to open the list. A failed job stays for a day, or until you clear it. That only hides it in your dock.

### When a PC can't be reached

When a PC can't be reached, its sessions stay in the list, dimmed, with the time of the last contact. The dock keeps trying to connect, and **Reconnect** tries at once. The line of the PC shows the reason, for example an error from SSH.

You can paste an image into a remote session as usual. The dock sends it to the other PC and saves it there for a day, in `%LOCALAPPDATA%\ClaudeDock\pasted`.

The media strip shows the images and videos of a remote session. They are loaded from the other PC when you look at them, and nothing is saved here. SVG drawings are left out, because they can hold code.

The path of any other file isn't a link in a remote terminal, because the file is on the other PC. A plan is shown in the terminal itself, not in the plan window, and you answer it there.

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

Scripts and Claude sessions can open dock terminals, type into the ones they opened, close them and list the Claude sessions with `claude-dock-ctl.exe`. With `--pc`, the same works on your other PCs. Programs can also use the named pipe `\\.\pipe\claude-dock`. See [docs/terminal-api.md](docs/terminal-api.md), or run `claude-dock-ctl --help`.

## License

Claude Dock is released under the [MIT License](LICENSE).
