# <img src="src-tauri/icons/icon.svg" alt="" width="40" align="top"> Claude Dock

Claude Dock is a small Windows panel that shows every Claude Code session on your machine and what each one is doing. It can also run Claude in terminals that open beside the panel.

![Claude Dock: on the left, the sessions of two PCs; on the right, an open terminal with the images and the video that its session made](docs/images/ClaudeDockImage.png)

## What it does

- Lists your Claude Code sessions, grouped by project. Each one shows whether it is working, idle or waiting for you. Sessions in git worktrees are listed under their main repo.
- Brings a session's window to the front when you click it.
- Counts how many sessions need your attention, and can send a Windows notification when one does.
- Opens Claude in embedded terminals beside the panel. These terminals keep running when the dock is upgraded. You can choose their font, spacing, colors and line length in Settings.
- Shows your 5-hour and weekly plan usage, and when each resets. The weekly Fable limit appears once you have used some of it.
- Shows the images and videos a session produces, and can open a session's plan in its own window for review.
- Shows the Claude sessions on your other PCs too, and lets you use them from here. See [Sessions on other PCs](#sessions-on-other-pcs).
- Lives in the system tray, and can start there without showing the panel. The panel can stay on top of other windows, or not.

To open a Claude terminal in a folder, drag the + button onto that folder in File Explorer. You can also click the button and pick a folder, for example one you used recently, or drag a folder from Explorer and drop it anywhere on the dock.

![Dragging the + button onto a folder in File Explorer opens a Claude terminal in that folder](docs/images/ClaudeDockNewTerminal.gif)

## Where it finds sessions

Claude Dock lists every Claude Code session that runs on Windows, wherever it was started. Sessions inside WSL are not listed. It has been tested with:

- Claude in a terminal, including Windows Terminal and the dock's own terminals
- the Claude Code extension for VS Code
- Claude in JetBrains Rider's built-in terminal

The dot beside a session shows what it's doing:

| Dot | Meaning |
|---|---|
| Amber | It needs you: a question, a permission or a plan to approve |
| Green | Working |
| Blue | Running a background task, and you can already type |
| White | Finished while you were away |
| Gray | Idle |
| Red | A dock terminal with no Claude session in it, for example because Claude didn't start |

Beside the dot, the dock writes out only "Needs you". You can turn the names of the other states on in Settings, under **Status names**.

Clicking a session brings its IDE window or dock terminal to the front. The dock also recognizes Cursor, Windsurf, IntelliJ IDEA, WebStorm, PyCharm, CLion, GoLand, PhpStorm and RubyMine, so clicking should work there too, but those are untested. Sessions in any other program are listed, but clicking them does nothing. That includes Windows Terminal, because it doesn't say which window or tab runs which program.

The arrows beside the dock's title go back and forward through the sessions you visited. The back and forward buttons of a mouse do the same while the pointer is over the dock or its terminal window. A session leaves this history when it closes.

Some tools run Claude Code in the background through the TypeScript Agent SDK, for example Rider's AI Assistant. The dock hides those sessions by default. To show them, turn off **Hide SDK sessions** in Settings.

## Sessions on other PCs

If you run Claude Code on more than one Windows PC, one dock can show all of it. Sessions from your other PCs appear in the same list as your local ones. Click one and its terminal opens beside the dock with the conversation so far, ready for you to type.

### How it works

Every PC runs its own Claude Dock, which looks after the sessions on that PC. Your dock connects to the others over SSH. SSH handles the sign-in, so the dock never stores a key or password, and it doesn't open a network port of its own.

The sessions always run on their own PC, so they keep going if the connection drops or you close your dock. You see a remote conversation only while you're connected, and the dock doesn't save any of it on your PC.

### Set it up

On each PC you want to reach:

1. Install Claude Dock with `build-and-run.bat`. When it asks to add its hooks to Claude Code, say yes, because that's how it knows what each session is doing.
2. In Settings, turn on **Start at login**. The dock runs on your desktop, so you need to be signed in to Windows on that PC. If nobody sits at it, turn on **Start in the tray** too. While the panel is hidden, it skips its animations and doesn't measure how busy the PCs are.
3. In Settings, under **Other PCs**, turn on **Let other PCs connect**. It's off by default.
4. Set up the OpenSSH server that comes with Windows, and let your SSH key sign in as the Windows user who runs the dock. If that user is an administrator, limit the key as described below.

On the PC you work at:

1. Check that `ssh user@pc` signs in without asking for a password. The first time, SSH also asks you to confirm the other PC's key.
2. In Settings, under **Other PCs**, enter a name and the same `user@pc`, then click **Add**. You can also use a host name from your SSH configuration.

Keep your SSH key safe. Anyone who can sign in to a PC with it can also type into the dock terminals there.

#### Limit the key

When an administrator signs in over SSH, Windows gives that connection full administrator rights without asking. The dock doesn't need them, so it's safer to use a key that can only start the dock's connection program. Then a stolen key doesn't give anyone an administrator shell, and a harmful program on the other PC can't use the dock's sign-in to become an administrator.

1. Make a key just for the dock, for example with `ssh-keygen -t ed25519 -f %USERPROFILE%\.ssh\claude_dock`. Then add the PC to `%USERPROFILE%\.ssh\config`, so that `ssh` uses this key for it:

   ```
   Host desk
       HostName desk.local
       User me
       IdentityFile ~/.ssh/claude_dock
       IdentitiesOnly yes
   ```

2. On the other PC, copy `%LOCALAPPDATA%\ClaudeDock\bin\claude-dock-remote.exe` to `C:\Program Files\ClaudeDock`. You need administrator rights for this, and that's the point: other programs can't replace the file there.
3. Still on the other PC, open `C:\ProgramData\ssh\administrators_authorized_keys` and put this in front of the key, on the same line. Change the addresses to match your network:

   ```
   from="192.168.1.0/24",restrict,command="C:\PROGRA~1\ClaudeDock\claude-dock-remote.exe"
   ```

4. In your dock's Settings, add the PC by the name from step 1, here `desk`.

From then on, `ssh desk` only starts the connection program and doesn't give you a shell. When you upgrade the dock on that PC, copy the program again. If you forget, the old copy keeps working until the dock reports a problem with the connection.

### Use it

Your PCs are listed below the plan usage:

- Click a PC's name to show only the sessions that run on it or have a job there. Click it again to show everything. The number after the name is how many sessions run there. On a PC with a [job queue](#jobs), the number beside the gear is how many jobs are running.
- Click the arrow beside the name to see that PC's jobs and how busy it is, with a bar for each graphics card. The dock measures this only while you have it open and are using this PC.
- Click the + button and choose a PC to open a terminal there, in a folder where you've used Claude Code before.

Remote sessions mostly work like local ones. You can rename, mute, close and resume them, and paste images into them. A few things are different:

- **Color:** a remote session has its PC's name and a colored edge, and its terminal has a line in the same color across the top. The dock picks the color from the PC's name, so it never changes by itself. You can choose another one in Settings.
- **Groups:** sessions of the same repository are grouped together, even when they run on different PCs. The dock goes by the repository name at the end of the `origin` address, or by the folder name if there's no `origin`. If a whole group runs on one other PC, the heading names that PC. If it's spread over several, the heading shows an icon with two screens.
- **Terminals only:** you can open a remote session only if it runs in a dock terminal. Others, such as sessions in VS Code, are just listed.
- **Notifications:** while your dock is connected, it shows the other PC's notifications, and the dock over there stays quiet. They say only which PC they're from, because Windows keeps old notifications in its notification center.
- **Plans:** you read and answer a plan in the terminal, not in the plan window.
- **Pasted images:** the dock sends the image to the other PC and keeps it there for a day, in `%LOCALAPPDATA%\ClaudeDock\pasted`.
- **Media strip:** images and videos are loaded from the other PC when you look at them, and nothing is saved on yours. SVG drawings are left out, because they can contain code.
- **File links:** paths to other kinds of files aren't clickable, because the files are on the other PC.
- **Terminal size:** a terminal can only have one size at a time. It follows the PC where you last clicked or typed in it, so on the other PC it may have empty space around it.

### Jobs

Some tools run tests, builds or other long work in a queue. Such a tool can tell the dock about its jobs by writing a small file on the PC where they run, and the dock there passes the news on to yours. The dock only shows jobs. It never starts, stops or changes them. The file is described in [docs/job-files.md](docs/job-files.md).

<img src="docs/images/ClaudeDockPcDetails.png" alt="The details of a PC: how busy its graphics card, processor and memory are, and below them one failed job with its reason, one running job and one waiting job" width="364">

- A PC's details list the jobs that are running or waiting and who asked for them. Failed jobs are listed too, with the reason.
- If a session asked for a job on another PC, you'll see the job on a line below that session.
- You get one notification when jobs on another PC fail, and one if a PC stops answering before its jobs are done. Jobs from muted sessions don't notify you when they fail.
- Point at "1 failed" to see which job failed and why, or click it to open the list. A failed job goes away after a day, or as soon as you clear it. Clearing it only hides it in your dock.

### When a PC can't be reached

Its sessions stay in the list, dimmed, with the time of the last contact. The PC's line shows the reason, such as an error from SSH. The dock keeps trying to connect by itself, and **Reconnect** makes it try right away.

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
