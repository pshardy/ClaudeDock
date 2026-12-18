# Claude Dock terminal control API

Claude Dock can open and close its own terminals on request from other programs. A script or a Claude session asks the dock to open a terminal in a folder and run a command there. The dock replies with a handle. Later, the caller passes that handle back to close the terminal.

This page is the complete reference. It is written for a reader with no other context, such as a Claude session that has been told the API exists. The API is Windows-only, like Claude Dock.

There are two ways to use it:

- **The `claude-dock-ctl` command-line program.** This is the simplest route from a script or a shell.
- **The raw JSON protocol on the named pipe `\\.\pipe\claude-dock`.** Use it from any language that can open a file. The CLI is a thin client for this protocol.

Claude Dock must be running for either to work.

## What a dock terminal is

A dock terminal is a PowerShell running in a pseudo-terminal that Claude Dock owns. It appears as a row in the dock's terminal list, and the dock's terminal window shows its output. Opening one through this API does exactly what the dock's "new terminal" button does. The only difference is what gets typed: the button types `claude`, and the API types the caller's command.

Rules that follow from this:

- **The command is typed into PowerShell and Enter is pressed.** It is not run as the terminal's own process. Use PowerShell syntax for the command line.
- **The shell stays open after the command exits.** The output stays readable, and the user can keep working in the terminal. If the command should end the terminal, finish the line with `; exit`.
- **The shell is `pwsh.exe` if it is on the dock's PATH, otherwise `powershell.exe`.** The shell loads the user's normal profile.
- **A Claude session started in a dock terminal shows up in the dock as dock-hosted.** Its row links to the terminal, exactly as for sessions started from the dock itself.
- **Closing a terminal ends the shell and everything running in it,** including a Claude session. The conversation itself is saved on disk and can be resumed later with `claude --resume <session-id>`.
- **Terminals outlive Claude Dock's own process.** The shells run in a separate process, the terminal host (`claude-dock-pty-host.exe`), so they keep running while the dock restarts, crashes or is upgraded, and the dock shows them again when it starts. Quitting the dock from the tray asks whether to keep the terminals running or close them.

## The command-line program

`claude-dock-ctl.exe` is installed in the same folder as `claudedock.exe`. In a development build, that folder is `src-tauri\target\debug\`. Inside a dock terminal, the variable `CLAUDE_DOCK_CTL` holds the program's full path.

```
claude-dock-ctl term open --cwd <folder> [--command "<line>"] [--title <name>] [--no-focus]
claude-dock-ctl term open --cwd <folder> [--title <name>] [--no-focus] -- <program> [args...]
claude-dock-ctl term close <id>
claude-dock-ctl app info
claude-dock-ctl --help
```

### `term open`

| Option | Meaning |
|---|---|
| `--cwd <folder>` | Required. The folder the shell starts in. It must exist. A file path opens the file's parent folder. |
| `--command "<line>"` | One PowerShell command line, typed verbatim. It must not contain control characters such as a newline or a tab. |
| `-- <program> [args...]` | Instead of `--command`. Everything after `--` is one program and its arguments. The dock quotes each of them for PowerShell, so spaces, quotes, `$` and backticks arrive exactly as given. |
| `--title <name>` | The name shown for the terminal in the dock. The default is the folder name. While a Claude session runs in the terminal, the dock shows the session's title instead. |
| `--no-focus` | Add the terminal without showing it. By default, the new terminal is selected, which shows the dock and focuses the terminal. |

With neither `--command` nor `--`, the terminal opens with nothing typed.

On success, `term open` prints one JSON line to stdout and exits with 0:

```json
{"cwd":"D:\\Dev\\MyRepo","id":"t1792940491458-1","shell_pid":64428,"title":"MyRepo"}
```

Keep `id`, because it is the handle that `term close` takes. `shell_pid` is the process id of the terminal's PowerShell.

### `term close`

`term close <id>` closes the terminal with that handle. It prints nothing on success.

### `app info`

`app info` prints one JSON line that describes the running dock, and exits with 0:

```json
{"debug":false,"exe":"C:\\Users\\me\\AppData\\Local\\ClaudeDock\\app\\claudedock.exe","live_terminals":3,"pending_plans":0,"pid":35816,"pty_host_build":"d473c7ab1d4c8237","takeover":true}
```

| Field | Meaning |
|---|---|
| `pid` | The dock's process id. |
| `exe` | The full path of the running `claudedock.exe`. |
| `debug` | Whether this is a debug build. |
| `pty_host_build` | The build id of the terminal host that this dock starts for new terminals. |
| `takeover` | Whether the dock can hand over to a newer build without closing its terminals. It is always true when the dock answers. |
| `live_terminals` | Dock terminals whose shell is still running. |
| `pending_plans` | Plan approvals waiting in the dock's plan window. |

`scripts/upgrade-release.ps1` uses it to tell whether the running dock can hand over. A dock built before this command existed rejects it with exit code 1.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Success. |
| 1 | The dock rejected the request, for example because of a missing folder or a bad command, or the shell failed to start. The reason is on stderr. |
| 2 | Claude Dock is not running, or it did not answer within 10 seconds. |
| 3 | `term close` only: no terminal with that handle is open. Treat this as "already closed". |
| 64 | The command line given to `claude-dock-ctl` is wrong. |

### Examples

PowerShell, starting a script that launches a Claude session, and closing it later:

```powershell
# The path of claude-dock-ctl.exe, which sits beside claudedock.exe. Inside a dock terminal, use $env:CLAUDE_DOCK_CTL instead.
$ctl = 'C:\Projects\ClaudeDock\src-tauri\target\release\claude-dock-ctl.exe'
$t = & $ctl term open --cwd 'D:\Dev\MyRepo' --title 'Agent 3' --command '.\start-agent.ps1 -Task 3' | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'Claude Dock did not open the terminal' }
# ... later ...
& $ctl term close $t.id
```

PowerShell, using the `--` form so that no quoting is needed for the arguments:

```powershell
& $ctl term open --cwd 'D:\Dev\MyRepo' --no-focus -- claude --model opus "fix the failing tests"
```

Bash (Git Bash on Windows):

```bash
CTL=/c/Projects/ClaudeDock/src-tauri/target/release/claude-dock-ctl.exe
out=$("$CTL" term open --cwd /d/Dev/MyRepo --command 'claude "review the last commit"')
id=$(printf '%s' "$out" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
"$CTL" term close "$id"
```

A Claude session or script running inside a dock terminal can close its own terminal. This ends the session or script too:

```powershell
& $env:CLAUDE_DOCK_CTL term close $env:CLAUDE_DOCK_TERMINAL_ID
```

### Double quotes from Windows PowerShell 5.1

Windows PowerShell 5.1 drops double quotes that are inside an argument when it starts a native program such as `claude-dock-ctl`. So `--command 'Set-Content a.txt "x y"'` reaches the dock as `Set-Content a.txt x y`. PowerShell 7.3 and later, bash, and the raw protocol are not affected. In Windows PowerShell 5.1, use one of these instead:

- Write each inner double quote as `\"`, as in `--command 'Set-Content a.txt \"x y\"'`.
- Use single quotes inside the command line.
- Use the `--` form for arguments with spaces, which needs no inner quotes at all.

## The raw protocol

A client opens `\\.\pipe\claude-dock` for reading and writing and writes one request: a JSON object on one line, ending in a newline. The dock answers with exactly one JSON line on the same connection, whether the request succeeded or failed. A client may send several requests on one connection, reading each reply before sending the next request. The text is UTF-8.

A debug build of Claude Dock serves `\\.\pipe\claude-dock-dev` instead, so it can run beside a release build. A debug `claude-dock-ctl` talks to that pipe. Inside a dock terminal, `CLAUDE_DOCK_PIPE` holds the pipe of the dock that owns the terminal, and the examples below read it.

The same pipe also carries Claude Code hook events from Claude Dock's hook helper. A line is treated as a control request when it is a JSON object with an `op` key.

### Requests

`term_open` opens a terminal:

| Field | Type | Meaning |
|---|---|---|
| `op` | string | `"term_open"` |
| `request_id` | string, optional | Any value. It is echoed in the reply so the client can pair replies with requests. |
| `cwd` | string, required | The folder the shell starts in. It must exist. A file path opens the file's parent folder. Forward slashes are accepted. |
| `command` | string, optional | One PowerShell command line, typed verbatim. It must not contain control characters (CR, LF, tab, ESC and the rest). A blank string counts as no command. |
| `argv` | array of strings, optional | A program and its arguments. The dock builds `& 'program' 'arg1' ...`, quoting each element as a PowerShell single-quoted string. An element must not contain control characters either. |
| `title` | string, optional | The terminal's name in the dock. The default is the folder name. |
| `focus` | boolean, optional | Default `true`, which selects the new terminal and shows and focuses it. `false` adds it without changing what the dock shows. |

Give at most one of `command` and `argv`. With neither, the shell opens with nothing typed.

`app_info` describes the running dock. It has no fields besides `op` and `request_id`. Its reply carries an `app` object with the fields listed under `app info` above.

`term_close` closes a terminal:

| Field | Type | Meaning |
|---|---|---|
| `op` | string | `"term_close"` |
| `request_id` | string, optional | Echoed in the reply. |
| `id` | string, required | The handle from a `term_open` reply. |

Unknown fields are ignored, so a client written for a later version still works with an earlier dock, as long as it does not need the newer behavior.

### Replies

A successful `term_open`:

```json
{"api_version":1,"request_id":"r1","ok":true,"terminal":{"id":"t1792940491458-1","cwd":"D:\\Dev\\MyRepo","title":"MyRepo","shell_pid":64428}}
```

A successful `app_info`:

```json
{"api_version":1,"request_id":"r4","ok":true,"app":{"pid":35816,"exe":"C:\\...\\claudedock.exe","debug":false,"pty_host_build":"d473c7ab1d4c8237","takeover":true,"live_terminals":3,"pending_plans":0}}
```

A successful `term_close` carries no `terminal`:

```json
{"api_version":1,"request_id":"r2","ok":true}
```

A failure:

```json
{"api_version":1,"request_id":"r3","ok":false,"error":{"code":"not_found","message":"That terminal is no longer open."}}
```

`request_id` is `null` when the request had none or could not be parsed. `api_version` is 1 for this version of the protocol. It changes only when a change would break existing clients.

| `error.code` | Meaning |
|---|---|
| `invalid_request` | The request is wrong: a malformed object, an unknown `op`, a missing field, both `command` and `argv`, a control character in the command, or a `cwd` that is not an existing folder. Nothing was opened. |
| `not_found` | `term_close` named a handle that is not open. The user may have closed the terminal, an earlier request may have closed it, or the dock may have restarted. |
| `spawn_failed` | The request was valid, but the pseudo-terminal or the shell failed to start, or the dock was still starting up. |

`error.message` is a sentence meant for a person, and its wording may change. Program against `error.code`.

### Connecting

The dock keeps one idle pipe instance and creates the next one as soon as a client connects. If many clients connect at the same moment, opening the pipe can fail with `ERROR_PIPE_BUSY` (Windows error 231). Retry after about 50 ms. `claude-dock-ctl` retries for up to 2 seconds. If the pipe does not exist (Windows error 2), Claude Dock is not running.

### Python example

```python
import json

import os

# Inside a dock terminal, CLAUDE_DOCK_PIPE names the pipe of the dock that owns it.
PIPE = os.environ.get('CLAUDE_DOCK_PIPE', r'\\.\pipe\claude-dock')

def request(req):
    with open(PIPE, 'r+b', buffering=0) as pipe:
        pipe.write((json.dumps(req) + '\n').encode('utf-8'))
        return json.loads(pipe.readline())

reply = request({'op': 'term_open', 'request_id': 'py-1', 'cwd': r'D:\Dev\MyRepo',
                 'argv': ['claude', 'summarize the open issues'], 'focus': False})
if not reply['ok']:
    raise RuntimeError(reply['error']['message'])
handle = reply['terminal']['id']
# ... later ...
request({'op': 'term_close', 'request_id': 'py-2', 'id': handle})
```

### PowerShell example

This example sends two requests on one connection:

```powershell
# NamedPipeClientStream takes the short name, without the \\.\pipe\ prefix.
$name = if ($env:CLAUDE_DOCK_PIPE) { $env:CLAUDE_DOCK_PIPE -replace '^\\\\\.\\pipe\\', '' } else { 'claude-dock' }
$pipe = New-Object System.IO.Pipes.NamedPipeClientStream('.', $name, [System.IO.Pipes.PipeDirection]::InOut)
$pipe.Connect(2000)
$writer = New-Object System.IO.StreamWriter($pipe)
$writer.AutoFlush = $true
$reader = New-Object System.IO.StreamReader($pipe)

$open = @{ op = 'term_open'; request_id = 'ps-1'; cwd = 'D:\Dev\MyRepo'; command = 'claude'; focus = $false }
$writer.WriteLine(($open | ConvertTo-Json -Compress))
$reply = $reader.ReadLine() | ConvertFrom-Json

$close = @{ op = 'term_close'; request_id = 'ps-2'; id = $reply.terminal.id }
$writer.WriteLine(($close | ConvertTo-Json -Compress))
$reader.ReadLine() | ConvertFrom-Json
$pipe.Dispose()
```

## Handles

A handle is the terminal id, a string such as `t1792940491458-1`. Treat it as opaque. It stays valid until the terminal is closed, whether by `term_close`, by the user in the dock, or by quitting the dock with "Close terminals". Handles survive a restart or an upgrade of the dock, because the terminals do. While the dock is restarting, which takes a few seconds, requests fail with exit code 2 and should be retried. Any handle can close any dock terminal, including one the user opened from the dock.

A terminal whose shell has exited, for example after `exit`, stays in the dock list with its output until it is closed. Its handle stays valid until then, and `term_close` removes it.

## Environment of a dock terminal

Every dock terminal's shell, and everything started in it, has these variables:

| Variable | Value |
|---|---|
| `CLAUDE_DOCK_TERMINAL_ID` | The terminal's own handle. |
| `CLAUDE_DOCK_CTL` | The full path of `claude-dock-ctl.exe`. For a dock installed by `scripts/upgrade-release.ps1`, this is the copy in `%LOCALAPPDATA%\ClaudeDock\bin\`, whose path stays the same across upgrades. For a dock run from a build folder, it is the copy beside the dock's executable, and it is set only when that copy exists. |
| `CLAUDE_DOCK_PIPE` | The full name of the pipe this dock serves, such as `\\.\pipe\claude-dock`. |
| `FORCE_HYPERLINK` | `1`, which tells Claude Code that the terminal can show clickable links. |

The rest of the environment is Claude Dock's own, which it inherited when it started. It is not the caller's environment. One exception applies when Claude Dock itself was started from inside a Claude session. In that case the dock removes the variables that describe that session, such as `CLAUDECODE` and `CLAUDE_CODE_CHILD_SESSION`, so a `claude` in a dock terminal starts as an independent session. User configuration such as `CLAUDE_CONFIG_DIR` is kept. The list is `PARENT_SESSION_VARS` in `src-tauri/src/term/mod.rs`. To pass a value to the command, put it in the command line, as in `--command '$env:MY_TASK = ''3''; .\start-agent.ps1'`.

## Things the caller should expect

- **Execution policy.** Windows PowerShell's default execution policy blocks `.ps1` scripts. If `--command .\start.ps1` does nothing, the policy is the likely cause. Run the script as `powershell -ExecutionPolicy Bypass -File .\start.ps1`, for example through the `--` form.
- **Claude Code start-up prompts.** A folder that Claude Code has not seen before shows a "Do you trust this folder?" prompt. Claude Code can also ask other questions at start-up. The user answers these in the visible terminal. A terminal opened with `focus: false` waits unseen until the user selects it.
- **Focus.** By default, every open request shows the dock and moves keyboard focus to the new terminal. Use `focus: false` (`--no-focus`) when opening several terminals, or when opening one while the user is working elsewhere.
- **Timing.** The reply arrives once the shell process has started. That happens before the shell has run the command, so do not assume the command has finished, or even started, when the reply arrives.

## Security

The pipe uses the default Windows access rules for a named pipe. Only the user who runs Claude Dock, SYSTEM and Administrators can write to it. Other users get read access only. Low-integrity processes, such as sandboxed browser tabs, cannot write to it either. The API therefore lets a client do nothing that a program running as the same user could not already do. If the pipe's creation code in `named_pipe.rs` ever sets its own security descriptor, it must keep these limits, because a writer can run any command as the dock's user.

## For maintainers

The protocol is implemented in `src-tauri/src/ipc/control.rs`, and the CLI in `src-tauri/src/bin/claude-dock-ctl.rs`. The pipe server is `src-tauri/src/ipc/named_pipe.rs`, and opening a terminal goes through `TermManager::create` in `src-tauri/src/term/mod.rs`. A change to the protocol must update this page, `control.rs` and the CLI together. The test `replies_serialize_to_the_documented_shape` in `control.rs` checks the reply shapes shown above.
