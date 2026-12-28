# Claude Dock terminal control API

Claude Dock can open and close its own terminals on request from other programs. A script or a Claude session asks the dock to open a terminal in a folder and run a command there. The dock replies with a handle. Later, the caller passes that handle back to type into the terminal or to close it. A program can also list the Claude sessions that the dock shows.

All of this also works on another PC that is set up in the dock's settings. The dock on this PC passes the request on to the dock there. See [Other PCs](#other-pcs).

This page is the complete reference. It is written for a reader with no other context, such as a Claude session that has been told the API exists. The API is Windows-only, like Claude Dock.

There are two ways to use it:

- **The `claude-dock-ctl` command-line program.** This is the simplest route from a script or a shell.
- **The raw JSON protocol on the named pipe `\\.\pipe\claude-dock`.** Use it from any language that can open a file. The CLI is a thin client for this protocol.

Claude Dock must be running for either to work.

## What a dock terminal is

A dock terminal is a PowerShell running in a pseudo-terminal that Claude Dock owns. The dock's terminal window shows its output. In the dock's panel, the Claude session that runs in it has a row, or the terminal itself while no session does. Opening one through this API does exactly what the dock's "new terminal" button does. The only difference is what gets typed: the button types `claude`, and the API types the caller's command.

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
claude-dock-ctl term open --cwd <folder> [options] [--command "<line>"]
claude-dock-ctl term open --cwd <folder> [options] -- <program> [args...]
claude-dock-ctl term type <id> [--text "<line>"] [--key <name>]... [--no-enter] [--pc <id>]
claude-dock-ctl term close <id> [--pc <id>]
claude-dock-ctl session list [--pc <id>]
claude-dock-ctl pc list
claude-dock-ctl app info [--pc <id>]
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
| `--env <NAME=value>` | Sets an environment variable in the terminal's shell. Can be repeated. `--env NAME` takes the value from the environment of `claude-dock-ctl` itself. Use that form for a secret, because other programs on the PC can see a command line. Names that start with `CLAUDE_DOCK_` are refused, because the dock sets those. All variables together may have up to 32,768 characters. |
| `--request-key <key>` | The caller's own name for this request, with up to 200 characters. See [Repeating a request](#repeating-a-request). |
| `--pc <id>` | Opens the terminal on another PC. See [Other PCs](#other-pcs). |

With neither `--command` nor `--`, the terminal opens with nothing typed.

On success, `term open` prints one JSON line to stdout and exits with 0:

```json
{"cwd":"D:\\Dev\\MyRepo","id":"t1792940491458-1","shell_pid":64428,"title":"MyRepo"}
```

Keep `id`, because it is the handle that `term type` and `term close` take. `shell_pid` is the process id of the terminal's PowerShell. With `--pc`, the line also has `pc`. When an earlier request with the same key opened the terminal, it also has `"existing":true`.

### `term type`

`term type <id>` types into a terminal that was opened with `term open`. A terminal that the user opened is refused with exit code 1, so that a script can't type into the user's own work.

| Option | Meaning |
|---|---|
| `--text "<line>"` | One line of text, without control characters. Enter is pressed after it, unless `--no-enter` or `--key` is given. |
| `--key <name>` | Presses a key after the text: `enter`, `escape`, `tab`, `up`, `down`, `left` or `right`. Can be repeated, up to 20 times. The keys are pressed in the given order. |
| `--no-enter` | Types the text without pressing Enter. |

It prints nothing on success. Success means that the text was sent to the terminal. It doesn't mean that the program in it has read the text.

### `term close`

`term close <id>` closes the terminal with that handle. It prints nothing on success.

### `session list`

`session list` prints one JSON line with every Claude session that the dock lists, including the ones that ended recently. The output is always JSON. The option `--json` is accepted and changes nothing.

```json
{"sessions":[{"id":"5f0c...","terminal_id":"t1792940491458-1","name":"Fix the tests","cwd":"D:\\Dev\\MyRepo","state":"needs_answer","state_since":1792940512000,"waiting_for":"Claude needs your permission","started_at":1792940495000,"ended_at":null,"host":"Dock"}]}
```

| Field | Meaning |
|---|---|
| `id` | The Claude session's id, as `claude --resume` takes it. |
| `terminal_id` | The handle of the dock terminal it runs in, or null for a session outside dock terminals. |
| `name` | The name that the user gave it, or else its title. Null while it has neither. |
| `state` | `working`, `needs_answer`, `idle`, `ended`, or `unknown`. |
| `state_since`, `started_at`, `ended_at` | Times in milliseconds since 1970, or null. |
| `waiting_for` | What Claude waits for, while the state is `needs_answer`. |
| `host` | What the session runs in, such as `Dock` or `CLI`. |

A session appears in the list a few seconds after `claude` starts. To find the session of a terminal, look for the terminal's handle in `terminal_id`. Before Claude starts a session, it can ask a question, such as whether to trust the folder. No session is listed then, and the question is seen only in the terminal.

With `--pc`, the line also has `pc`, an object with the fields of `pc list`. If that PC isn't reachable, the exit code is 4. The line is still printed, with the sessions that were known last.

### `pc list`

`pc list` prints one JSON line with the other PCs that are set up in the dock's settings:

```json
{"pcs":[{"id":"desk","name":"Desk","reachable":true,"last_contact":1792940512000}]}
```

`id` is what `--pc` takes. `last_contact` is the time when that PC last sent anything, or null if it hasn't yet.

### `app info`

`app info` prints one JSON line that describes the running dock, and exits with 0:

```json
{"debug":false,"exe":"C:\\Users\\me\\AppData\\Local\\ClaudeDock\\app\\claudedock.exe","live_terminals":3,"pending_plans":0,"pid":35816,"pty_host_build":"d473c7ab1d4c8237","takeover":true,"features":["pc","env","request_key"]}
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
| `features` | Later additions to the protocol that this dock supports. See [Requests](#requests). |

`scripts/upgrade-release.ps1` uses it to tell whether the running dock can hand over. A dock built before this command existed rejects it with exit code 1.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Success. |
| 1 | The dock rejected the request, for example because of a missing folder, a bad command, a terminal that the user opened, or a dock that is too old. Also when the shell failed to start, or the dock is still starting. The reason is on stderr. |
| 2 | Claude Dock is not running on this PC, or it did not answer within 10 seconds, or within 30 seconds with `--pc`. |
| 3 | No terminal with that handle is open. For `term close`, treat this as "already closed". For `term open`, the terminal of that request key has been closed. |
| 4 | With `--pc` only: the other PC is not reachable. Nothing was done there. For `session list`, also when the PC has just connected and hasn't sent its sessions yet. |
| 5 | With `--pc` only: the other PC didn't answer within 20 seconds, or the connection ended first. The request may have been carried out. |
| 6 | With `--pc` only: the request was right, but the shell failed to start there. On this PC, that is code 1. |
| 64 | The command line given to `claude-dock-ctl` is wrong. |

### Repeating a request

After exit code 2 or 5, a caller can't know whether the terminal was opened. With `--request-key`, it can send the same request again without starting the work twice:

- If no request with this key was carried out, the terminal is opened now.
- If a terminal was opened with this key, that terminal is returned with `"existing":true`, and nothing is started. The folder and the command of the repeated request are not compared.
- If that terminal has been closed since, the exit code is 3, and nothing is started.

The dock that has the terminal keeps the key for as long as the terminal exists, also across a restart of the dock. After the terminal is closed, it remembers the key for 24 hours, or until the dock restarts. A dock from before this option forgets the keys of all terminals when it runs, for example after a rollback. If the dock can't read one of its terminal hosts, it can't tell whether a key was used, and the request fails with an error instead of opening a terminal. Use a new key for each piece of work.

### Other PCs

With `--pc <id>`, the dock on this PC passes the request on to the dock on that PC, over the connection that the panel uses. The README explains how to set up a PC. Everything then refers to the other PC: the folder must exist there, and the handle names a terminal there. The terminal runs with the rights and the environment of the user who is signed in there.

No window opens on the other PC. Without `--no-focus`, the dock on this PC shows the new terminal. The user can also open it from the panel at any time and answer a question that Claude asks before its session starts.

Both docks must be new enough. If one is too old, the exit code is 1, and nothing is done.

```powershell
$t = & $ctl term open --pc desk --cwd 'E:\Dev\MyRepo' --no-focus --request-key 'task-3' --env 'MY_TASK=3' -- claude 'fix the failing tests' | ConvertFrom-Json
& $ctl session list --pc desk
& $ctl term type $t.id --pc desk --text 'also update the changelog'
& $ctl term close $t.id --pc desk
```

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
| `env` | object, optional | Environment variables for the shell, as names with string values. |
| `request_key` | string, optional | See [Repeating a request](#repeating-a-request). |

Give at most one of `command` and `argv`. With neither, the shell opens with nothing typed.

`app_info` describes the running dock. It has no fields besides `op` and `request_id`. Its reply carries an `app` object with the fields listed under `app info` above.

`term_close` closes a terminal:

| Field | Type | Meaning |
|---|---|---|
| `op` | string | `"term_close"` |
| `request_id` | string, optional | Echoed in the reply. |
| `id` | string, required | The handle from a `term_open` reply. |

`term_type` types into a terminal that `term_open` opened:

| Field | Type | Meaning |
|---|---|---|
| `op` | string | `"term_type"` |
| `request_id` | string, optional | Echoed in the reply. |
| `id` | string, required | The handle from a `term_open` reply. |
| `text` | string, optional | One line of text without control characters. |
| `keys` | array of strings, optional | Keys to press after the text: `enter`, `escape`, `tab`, `up`, `down`, `left`, `right`. No Enter is added. |

`session_list` and `pc_list` have no fields besides `op` and `request_id`. Their replies carry `sessions` and `pcs`, with the entries shown under `session list` and `pc list` above.

Every request except `pc_list` can have the field `pc`, a string with the id of another PC. To use this PC, leave the field out. A null is refused. The dock there then carries it out. A `terminal` in the reply also has `pc`.

An older dock ignores `pc`, `env` and `request_key`, and would open a terminal on this PC that was meant for another one. So before a client uses one of them, it must send `app_info` and check that `features` lists it. `claude-dock-ctl` does this by itself.

Other unknown fields are ignored too, so a client written for a later version still works with an earlier dock, as long as it does not need the newer behavior.

### Replies

A successful `term_open`:

```json
{"api_version":1,"request_id":"r1","ok":true,"terminal":{"id":"t1792940491458-1","cwd":"D:\\Dev\\MyRepo","title":"MyRepo","shell_pid":64428}}
```

A successful `app_info`:

```json
{"api_version":1,"request_id":"r4","ok":true,"app":{"pid":35816,"exe":"C:\\...\\claudedock.exe","debug":false,"pty_host_build":"d473c7ab1d4c8237","takeover":true,"live_terminals":3,"pending_plans":0,"features":["pc","env","request_key"]}}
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
| `not_found` | The request named a handle that is not open, or a `request_key` whose terminal has been closed. The user or an earlier request may have closed the terminal. For `term_type`, also a terminal whose shell has ended. |
| `not_allowed` | `term_type` named a terminal that the user opened. |
| `spawn_failed` | The request was valid, but the pseudo-terminal or the shell failed to start, or the dock was still starting up. |
| `unreachable` | The PC in `pc` is not connected. Nothing was done there. A `session_list` still carries `pc` and the `sessions` that were known last. |
| `no_answer` | The request was sent to the PC in `pc`, but no answer came. It may have been carried out. |
| `unsupported` | The dock on the PC in `pc` is too old for the request, or it answered with an error code that this dock doesn't know. |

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

The rest of the environment is Claude Dock's own, which it inherited when it started. It is not the caller's environment. One exception applies when Claude Dock itself was started from inside a Claude session. In that case the dock removes the variables that describe that session, such as `CLAUDECODE` and `CLAUDE_CODE_CHILD_SESSION`, so a `claude` in a dock terminal starts as an independent session. User configuration such as `CLAUDE_CONFIG_DIR` is kept. The list is `PARENT_SESSION_VARS` in `src-tauri/src/term/mod.rs`. To pass a value to the command, use `--env MY_TASK=3`. The dock never writes the values to its log.

## Things the caller should expect

- **Execution policy.** Windows PowerShell's default execution policy blocks `.ps1` scripts. If `--command .\start.ps1` does nothing, the policy is the likely cause. Run the script as `powershell -ExecutionPolicy Bypass -File .\start.ps1`, for example through the `--` form.
- **Claude Code start-up prompts.** A folder that Claude Code has not seen before shows a "Do you trust this folder?" prompt. Claude Code can also ask other questions at start-up. The user answers these in the visible terminal. A terminal opened with `focus: false` waits unseen until the user selects it.
- **Focus.** By default, every open request shows the dock and moves keyboard focus to the new terminal. Use `focus: false` (`--no-focus`) when opening several terminals, or when opening one while the user is working elsewhere.
- **Timing.** The reply arrives once the shell process has started. That happens before the shell has run the command, so do not assume the command has finished, or even started, when the reply arrives.

## Security

The pipe uses the default Windows access rules for a named pipe. Only the user who runs Claude Dock, SYSTEM and Administrators can write to it. Other users get read access only. Low-integrity processes, such as sandboxed browser tabs, cannot write to it either. `claude-dock-ctl` checks that the pipe belongs to the user, to an administrator or to the system before it sends anything, because another user's program could take the pipe's name while the dock isn't running. A client that sends secrets over the raw protocol should do the same. The API therefore lets a client do nothing that a program running as the same user could not already do. If the pipe's creation code in `named_pipe.rs` ever sets its own security descriptor, it must keep these limits, because a writer can run any command as the dock's user.

## For maintainers

The protocol is implemented in `src-tauri/src/ipc/control.rs`, and the CLI in `src-tauri/src/bin/claude-dock-ctl.rs`. The pipe server is `src-tauri/src/ipc/named_pipe.rs`, and opening a terminal goes through `TermManager::create_for_tool` in `src-tauri/src/term/mod.rs`. A change to the protocol must update this page, `control.rs` and the CLI together. The test `replies_serialize_to_the_documented_shape` in `control.rs` checks the reply shapes shown above.
