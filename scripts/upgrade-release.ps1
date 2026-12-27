<#
.SYNOPSIS
Builds Claude Dock and replaces the running dock with the new build, without
closing its terminals.

.DESCRIPTION
The dock's terminals run in a separate process, the PTY host, so the dock's own
process can be replaced while the shells and any Claude sessions in them keep
running. This script:

  1. Builds the release binaries (or, with -DebugBuild, the debug binaries).
     A release build first runs `pnpm install --frozen-lockfile`.
  2. Copies the build into %LOCALAPPDATA%\ClaudeDock\app\, and the hook and
     control helpers into %LOCALAPPDATA%\ClaudeDock\bin\. Nothing runs from
     src-tauri\target any more, so a build never has to stop a running dock.
     The dock always runs from the same path, app\claudedock.exe, because
     Windows keys a tray icon's settings by the exe's path: a new path would
     move the icon back into the hidden icons each time. A running exe cannot
     be overwritten, so it is renamed to claudedock.exe.old-<time> first.
  3. Asks the running dock to hand over to the new build (--takeover). The old
     dock starts the new one and exits; the new one reattaches to every
     terminal. With no dock running, it starts the new build.
  4. Waits until the new dock answers, then deletes the renamed old exes, the
     per-version folders that docks installed before 2026-12-17 ran from, and
     the folders of hosts that are no longer running. It also removes the
     Windows tray settings of exes that no longer exist under the install
     folder. If one of those showed its icon on the taskbar, the new dock's
     icon is shown there too.

The dock is unreachable for 2 to 5 seconds during step 3. Terminal output in
that gap is kept and shown when the new dock attaches. Hook events are written
to Claude Code's fallback log and replayed. A plan approval that is waiting in
the dock goes back to the terminal's own prompt.

First upgrade from a dock without a PTY host. A dock built before 2026-11-13
runs its shells inside its own process, so they end when it exits, and it
cannot hand over. The script recognises such a dock and migrates instead:

  a. It lists the old dock's terminals: each shell's folder, from the old
     dock's debug.log, and the Claude session running in it, if any, from
     Claude Code's sessions folder.
  b. It shows that list and asks before going on, unless -Yes is given.
  c. It ends the old dock, which ends its shells and sessions, and starts the
     new build.
  d. It opens a terminal in the new dock for each old one, in the same folder.
     A terminal that ran a Claude session runs `claude --resume <session id>`,
     so the conversation continues. A turn that was in progress is lost, and
     options the session was started with, such as --model, are not repeated.

If the script itself runs in one of the old dock's terminals, ending the old
dock would end the script too. It then continues in a console window of its
own, started through Explorer, and that window shows the rest of the run.

Rollback: check out the older commit and run the script again.

.PARAMETER SkipBuild
Use the binaries already in src-tauri\target instead of building.

.PARAMETER DebugBuild
Build and install the debug build into %LOCALAPPDATA%\ClaudeDock-dev instead.
The debug build has its own pipes and its own PTY host, so this never touches
a running release dock. A debug dock loads its page from the Vite dev server,
so `pnpm dev` must be running.

.PARAMETER Yes
Migrate from a dock without a PTY host without asking first.

.PARAMETER DryRun
Only print what would happen to the running dock and its terminals. Nothing
is built, installed, ended, started or reopened. The script sends the running
dock one `app_info` request, which an older dock rejects without effect.

.PARAMETER UseStaged
Internal. The install folder that an earlier run of this script already staged.
Used when the script continues in its own window during a migration.
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$DebugBuild,
    [switch]$Yes,
    [switch]$DryRun,
    [string]$UseStaged
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$profileName = if ($DebugBuild) { 'debug' } else { 'release' }
$out = Join-Path $repo "src-tauri\target\$profileName"
$rootName = if ($DebugBuild) { 'ClaudeDock-dev' } else { 'ClaudeDock' }
$root = Join-Path $env:LOCALAPPDATA $rootName
$pipePrefix = if ($DebugBuild) { 'claude-dock-dev-pty-' } else { 'claude-dock-pty-' }
# The dock's own pipe and app data folder. Keep in step with
# src-tauri/src/ipc/named_pipe.rs and the identifiers in tauri.conf.json and
# src-tauri/src/devbuild.rs.
$dockPipe = if ($DebugBuild) { '\\.\pipe\claude-dock-dev' } else { '\\.\pipe\claude-dock' }
$dockDataDir = Join-Path $env:APPDATA $(if ($DebugBuild) { 'com.claudedock.devbuild' } else { 'com.claudedock.dev' })
# The release build's app data folder, which also holds the debug build's
# usage-refresh folder.
$releaseDataDir = Join-Path $env:APPDATA 'com.claudedock.dev'
$claudeDir = if ($env:CLAUDE_CONFIG_DIR) { $env:CLAUDE_CONFIG_DIR } else { Join-Path $HOME '.claude' }
$appExe = 'claudedock.exe'
$hostExe = 'claude-dock-pty-host.exe'
$helpers = @('claude-dock-ctl.exe', 'claude-dock-hook.exe', 'claude-dock-remote.exe')

function Write-Step([string]$text) {
    Write-Host "== $text" -ForegroundColor Cyan
}

function Write-Note([string]$text) {
    Write-Host $text -ForegroundColor Yellow
}

# Runs claude-dock-ctl and returns its exit code and stdout. Windows PowerShell
# 5.1 turns a native program's stderr into an error record, which would stop the
# script under 'Stop', so the preference is relaxed for this call only.
function Invoke-Ctl([string]$ctl, [string[]]$arguments) {
    $saved = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $stdout = & $ctl @arguments 2>$null
        return [pscustomobject]@{ Code = $LASTEXITCODE; Out = ($stdout -join "`n") }
    } finally {
        $ErrorActionPreference = $saved
    }
}

# Describes the running dock by sending `app_info` on its pipe. State is one of:
#   'running'   a dock that can hand over; Info holds its `app_info` reply
#   'none'      no dock serves the pipe
#   'old'       a dock that rejects `app_info` as an unknown op, because it was
#               built before the PTY host existed
#   'starting'  a dock that is still starting up and cannot answer yet
#   'silent'    a dock that accepted the connection but never replied, such as
#               one built before the control API existed, or a hung one
# It speaks the pipe protocol itself (docs/terminal-api.md), so it needs no
# claude-dock-ctl and works before anything is built.
function Get-DockInfo([int]$connectMs = 2000) {
    $none = [pscustomobject]@{ State = 'none'; Info = $null }
    $name = $dockPipe -replace '^\\\\\.\\pipe\\', ''
    $pipe = New-Object System.IO.Pipes.NamedPipeClientStream('.', $name, [System.IO.Pipes.PipeDirection]::InOut)
    try {
        try { $pipe.Connect($connectMs) } catch { return $none }
        $writer = New-Object System.IO.StreamWriter($pipe)
        $writer.AutoFlush = $true
        $reader = New-Object System.IO.StreamReader($pipe)
        $writer.WriteLine('{"op":"app_info","request_id":"upgrade-script"}')
        $line = $reader.ReadLineAsync()
        if (-not $line.Wait(10000) -or -not $line.Result) {
            return [pscustomobject]@{ State = 'silent'; Info = $null }
        }
        $reply = $line.Result | ConvertFrom-Json
        if ($reply.ok) {
            return [pscustomobject]@{ State = 'running'; Info = $reply.app }
        }
        if ($reply.error.code -eq 'invalid_request') {
            return [pscustomobject]@{ State = 'old'; Info = $null }
        }
        # `spawn_failed` with "still starting up": the dock's state is not ready.
        return [pscustomobject]@{ State = 'starting'; Info = $null }
    } finally {
        $pipe.Dispose()
    }
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ClaudeDockPipe {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr CreateFileW(string name, uint access, uint share, IntPtr sa, uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool GetNamedPipeServerProcessId(IntPtr pipe, out uint pid);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr handle);
    // The process id of the server of pipe `name`, or 0 if it cannot be reached.
    public static uint ServerPid(string name) {
        for (int attempt = 0; attempt < 40; attempt++) {
            IntPtr h = CreateFileW(name, 0xC0000000, 0, IntPtr.Zero, 3, 0, IntPtr.Zero);
            if (h != new IntPtr(-1)) {
                uint pid;
                bool ok = GetNamedPipeServerProcessId(h, out pid);
                CloseHandle(h);
                return ok ? pid : 0;
            }
            if (Marshal.GetLastWin32Error() != 231) return 0; // 231: every instance is busy
            System.Threading.Thread.Sleep(50);
        }
        return 0;
    }
}
'@

# How many parent links lead from process $child up to process $ancestor, or
# -1 when $child does not descend from it.
function Get-Depth([int]$child, [int]$ancestor, $byId) {
    $seen = @{}
    $cur = $child
    $depth = 0
    while ($byId.ContainsKey($cur) -and -not $seen.ContainsKey($cur)) {
        $seen[$cur] = $true
        $depth++
        $parent = [int]$byId[$cur].ParentProcessId
        if ($parent -eq $ancestor) { return $depth }
        $cur = $parent
    }
    return -1
}

# Whether process $child descends from process $ancestor, by parent links.
function Test-Descendant([int]$child, [int]$ancestor, $byId) {
    $seen = @{}
    $cur = $child
    while ($byId.ContainsKey($cur) -and -not $seen.ContainsKey($cur)) {
        $seen[$cur] = $true
        $parent = [int]$byId[$cur].ParentProcessId
        if ($parent -eq $ancestor) { return $true }
        $cur = $parent
    }
    return $false
}

# Whether Claude Code has a transcript for session $id in any project folder.
function Test-Transcript([string]$id) {
    $projects = Join-Path $claudeDir 'projects'
    foreach ($dir in Get-ChildItem -LiteralPath $projects -Directory -ErrorAction SilentlyContinue) {
        if (Test-Path -LiteralPath (Join-Path $dir.FullName "$id.jsonl")) { return $true }
    }
    return $false
}

# The terminals of an old dock (pid $dockPid): one entry per shell that the dock
# started, with its folder and the Claude session in it, if any.
function Get-OldDockTerminals([int]$dockPid) {
    $procs = @(Get-CimInstance Win32_Process)
    $byId = @{}
    foreach ($p in $procs) { $byId[[int]$p.ProcessId] = $p }
    $dock = $byId[$dockPid]

    # The dock logs "TERM create ... pid=<shell pid> ... cwd=<folder>" for every
    # terminal. The log rolls over at 1 MB into debug.log.1, so read both.
    $cwdByShell = @{}
    foreach ($log in @("$dockDataDir\debug.log.1", "$dockDataDir\debug.log")) {
        if (-not (Test-Path $log)) { continue }
        foreach ($m in Select-String -Path $log -Pattern 'TERM create id=\S+ shell=\S+ pid=(\d+) .* cwd=(.+)$') {
            $cwdByShell[[int]$m.Matches[0].Groups[1].Value] = $m.Matches[0].Groups[2].Value.Trim()
        }
    }

    $shells = $procs | Where-Object {
        [int]$_.ParentProcessId -eq $dockPid -and
        $_.Name -in @('powershell.exe', 'pwsh.exe') -and
        $_.CreationDate -ge $dock.CreationDate
    } | Sort-Object CreationDate

    $terms = @()
    foreach ($shell in $shells) {
        $shellPid = [int]$shell.ProcessId
        $session = $null
        # The Claude session of this terminal is the process with a session
        # file that is nearest to the shell. A `claude` started from inside
        # that session, deeper in the tree, is not the terminal's own.
        $nearest = $null
        $nearestDepth = [int]::MaxValue
        foreach ($p in $procs) {
            $file = Join-Path $claudeDir "sessions\$($p.ProcessId).json"
            if (-not (Test-Path $file)) { continue }
            $depth = Get-Depth ([int]$p.ProcessId) $shellPid $byId
            if ($depth -gt 0 -and $depth -lt $nearestDepth) {
                $nearest = $p
                $nearestDepth = $depth
            }
        }
        foreach ($p in @($nearest | Where-Object { $_ })) {
            $file = Join-Path $claudeDir "sessions\$($p.ProcessId).json"
            $s = Get-Content -Raw $file | ConvertFrom-Json
            $id = $s.sessionId
            $hasTranscript = Test-Transcript $id
            # A session started with `claude --resume <id>` that has had no new
            # message may not have written a transcript under its own id yet.
            # The conversation then lives under the id it resumed.
            if (-not $hasTranscript -and $p.CommandLine -match '--resume\s+"?([0-9a-fA-F-]{36})') {
                if (Test-Transcript $Matches[1]) {
                    $id = $Matches[1]
                    $hasTranscript = $true
                }
            }
            $session = [pscustomobject]@{
                Id = $id; Name = $s.name; Status = $s.status; Cwd = $s.cwd
                ClaudePid = [int]$p.ProcessId; HasTranscript = $hasTranscript
            }
            break
        }
        $cwd = $cwdByShell[$shellPid]
        # The hidden usage-refresh session also runs a shell under the dock. It
        # is not in the log as a terminal, and it runs in a `refresh` folder
        # inside the release build's app data folder, for both builds (see
        # REFRESH_DIR in src-tauri/src/devbuild.rs). It is not a terminal to
        # reopen.
        if (-not $cwd -and $session -and $session.Cwd -like "$releaseDataDir\refresh*") { continue }
        if (-not $cwd -and $session) { $cwd = $session.Cwd }
        $terms += [pscustomobject]@{ ShellPid = $shellPid; Cwd = $cwd; Session = $session }
    }
    return $terms
}

# Ends the old dock and waits until its Claude sessions are gone too, so that
# none of them is still writing its transcript when the new dock resumes it.
function Stop-OldDock([int]$dockPid, $terms) {
    Stop-Process -Id $dockPid -Force
    $claudePids = @($terms | Where-Object { $_.Session } | ForEach-Object { $_.Session.ClaudePid })
    $deadline = (Get-Date).AddSeconds(10)
    while ((Get-Date) -lt $deadline) {
        $alive = @($claudePids | Where-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue })
        if ($alive.Count -eq 0 -and -not (Get-Process -Id $dockPid -ErrorAction SilentlyContinue)) { return }
        Start-Sleep -Milliseconds 250
    }
    foreach ($id in $claudePids) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }
}

# Opens a terminal in the new dock for each old terminal.
function Restore-Terminals([string]$ctl, $terms) {
    foreach ($t in $terms) {
        if (-not $t.Cwd -or -not (Test-Path -LiteralPath $t.Cwd -PathType Container)) {
            Write-Note "  skipped shell $($t.ShellPid): its folder is unknown or gone"
            continue
        }
        $arguments = @('term', 'open', '--cwd', $t.Cwd, '--no-focus')
        if ($t.Session -and $t.Session.HasTranscript) {
            $arguments += @('--', 'claude', '--resume', $t.Session.Id)
            $what = "claude --resume $($t.Session.Id)"
        } elseif ($t.Session) {
            # A session that never got a prompt has no transcript to resume.
            $arguments += @('--', 'claude')
            $what = 'claude (the old session had no conversation yet)'
        } else {
            $what = 'shell'
        }
        $r = Invoke-Ctl $ctl $arguments
        if ($r.Code -eq 0) {
            Write-Host "  reopened $($t.Cwd): $what"
        } else {
            Write-Note "  could not reopen $($t.Cwd) (claude-dock-ctl exit code $($r.Code))"
        }
    }
}

function Describe-Terminal($t) {
    $folder = if ($t.Cwd) { $t.Cwd } else { '(folder unknown)' }
    if ($t.Session) {
        $name = if ($t.Session.Name) { $t.Session.Name } else { $t.Session.Id }
        $plan = if ($t.Session.HasTranscript) { "resume $($t.Session.Id)" } else { 'start claude (no conversation yet)' }
        return "  $folder  Claude session '$name', $($t.Session.Status): $plan"
    }
    return "  $folder  shell: reopen in the same folder"
}

# A continuation file deletes itself when its window ends normally. One whose
# window was closed early stays behind, so remove those from earlier runs.
if (-not $DryRun) {
    Get-ChildItem -LiteralPath $env:TEMP -Filter 'claudedock-upgrade-*.cmd' -ErrorAction SilentlyContinue |
        Where-Object { $_.LastWriteTime -lt (Get-Date).AddMinutes(-5) } |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
}

# 1. Build.
if (-not $SkipBuild -and -not $UseStaged -and -not $DryRun) {
    Push-Location $repo
    try {
        if ($DebugBuild) {
            Write-Step 'Building the debug binaries'
            & cargo build --manifest-path src-tauri\Cargo.toml --bins
            if ($LASTEXITCODE -ne 0) { throw 'The debug build failed.' }
        } else {
            if (-not (Get-Command pnpm -ErrorAction SilentlyContinue)) {
                throw 'pnpm is not installed or not on the PATH. See Requirements in README.md.'
            }
            # Install the Node packages every time, so a pull that adds or
            # changes a dependency builds without a manual `pnpm install`. When
            # nothing changed, pnpm only checks and returns in a second or two.
            # --frozen-lockfile installs exactly what pnpm-lock.yaml lists and
            # fails, rather than rewriting the lockfile, if package.json disagrees.
            Write-Step 'Installing Node packages'
            & pnpm install --frozen-lockfile
            if ($LASTEXITCODE -ne 0) { throw 'pnpm install failed. If dev.bat is running, stop it and try again.' }

            # `tauri build` runs `cargo build --bins`, which builds the app with
            # its embedded page and also the PTY host and the three helpers. Do
            # not add a separate `cargo build` for them. It would run without
            # the Cargo feature `tauri/custom-protocol` that `tauri build`
            # turns on, so it would compile the whole crate a second time. If
            # it also built the app, it would replace claudedock.exe with one
            # that has no embedded page.
            Write-Step 'Building the release app and its helpers'
            & pnpm tauri build --no-bundle
            if ($LASTEXITCODE -ne 0) { throw 'The release build failed.' }
        }
    } finally {
        Pop-Location
    }
}

# 2. Stage the new version.
if ($UseStaged) {
    $appDir = $UseStaged
    if (-not (Test-Path (Join-Path $appDir $appExe))) { throw "$appDir holds no staged build." }
    Write-Step "Using the build staged in $appDir"
} elseif ($DryRun) {
    Write-Step 'Dry run: nothing is built or installed'
} else {
    foreach ($name in @($appExe, $hostExe) + $helpers) {
        if (-not (Test-Path (Join-Path $out $name))) {
            throw "$name is missing from $out. Build first, or drop -SkipBuild."
        }
    }
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    # Copies $name from the build into $dir, replacing the copy there. A file
    # that is running right now, such as the dock itself or a hook in
    # progress, cannot be overwritten, but it can be renamed, so it is renamed
    # to <name>.old-<time> and keeps running from there.
    function Install-File([string]$name, [string]$dir) {
        $src = Join-Path $out $name
        $dest = Join-Path $dir $name
        try {
            Copy-Item -LiteralPath $src -Destination $dest -Force
        } catch {
            # With no file to rename, the copy failed for another reason.
            if (-not (Test-Path -LiteralPath $dest)) { throw }
            Rename-Item -LiteralPath $dest -NewName "$name.old-$stamp"
            Copy-Item -LiteralPath $src -Destination $dest
        }
    }

    # The dock, and the host exe that the dock copies into host\<build id>\
    # (see ptyhost/client.rs). The helpers go here too, because a migration
    # reopens the old dock's terminals with this folder's claude-dock-ctl.
    $appDir = Join-Path $root 'app'
    Write-Step "Installing into $appDir"
    New-Item -ItemType Directory -Force -Path $appDir | Out-Null
    foreach ($name in @($appExe, $hostExe) + $helpers) {
        Install-File $name $appDir
    }

    # The helpers that Claude Code's settings.json and the dock's shells name.
    $bin = Join-Path $root 'bin'
    New-Item -ItemType Directory -Force -Path $bin | Out-Null
    foreach ($name in $helpers) {
        Install-File $name $bin
    }
    Get-ChildItem -LiteralPath $bin -Filter '*.old-*' -ErrorAction SilentlyContinue |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
}
$bin = Join-Path $root 'bin'
if ($appDir) {
    $newExe = Join-Path $appDir $appExe
    $newCtl = Join-Path $appDir 'claude-dock-ctl.exe'
}

# 3. Hand over, migrate, or start.
$before = Get-DockInfo
# A dock that is still starting has no pipe yet, so it reads as 'none'. If the
# script then started the new build, the starting dock would only show its
# panel, and the wait below would fail. So when a dock of this build kind is
# running but not answering yet, wait for its pipe. The kind is told apart by
# where the exe runs from.
function Test-DockProcess {
    foreach ($p in Get-Process claudedock -ErrorAction SilentlyContinue) {
        $isDebug = $p.Path -like '*\target\debug\*' -or $p.Path -like '*\ClaudeDock-dev\*'
        if ($isDebug -eq [bool]$DebugBuild) { return $true }
    }
    return $false
}
$deadline = (Get-Date).AddSeconds(30)
while ((Get-Date) -lt $deadline -and
       ($before.State -eq 'starting' -or ($before.State -eq 'none' -and (Test-DockProcess)))) {
    Start-Sleep -Milliseconds 500
    $before = Get-DockInfo
}
$migrated = $null
# The pid of the dock being replaced. The new dock runs from the same path, so
# step 4 tells it apart by pid.
$oldDockPid = if ($before.State -eq 'running') { [int]$before.Info.pid } else { 0 }
switch ($before.State) {
    'starting' {
        throw 'The running dock has not finished starting after 30 seconds. Run the script again later.'
    }
    'silent' {
        throw "A dock is running on $dockPipe but does not answer. Quit it from the tray, then run the script again."
    }
    'old' {
        $oldPid = [int][ClaudeDockPipe]::ServerPid($dockPipe)
        if ($oldPid -eq 0) { throw "The running dock answers on $dockPipe, but its process could not be found." }
        $terms = @(Get-OldDockTerminals $oldPid)
        if (-not (Test-Path (Join-Path $claudeDir 'sessions'))) {
            Write-Note "No Claude sessions folder at $claudeDir\sessions. If CLAUDE_CONFIG_DIR is set only in a shell profile, set it for this script too, or Claude sessions reopen as plain shells."
        }
        Write-Step "The running dock (pid $oldPid) was built before the PTY host existed"
        Write-Host 'It cannot hand over its terminals, so this upgrade ends them and reopens them'
        Write-Host 'in the new dock. Claude sessions continue with `claude --resume`; a turn in'
        Write-Host 'progress is lost. This happens once.'
        Write-Host ''
        if ($terms.Count -eq 0) {
            Write-Host '  The old dock has no terminals.'
        } else {
            $terms | ForEach-Object { Write-Host (Describe-Terminal $_) }
        }
        $busy = @($terms | Where-Object { $_.Session -and $_.Session.Status -eq 'busy' })
        if ($busy.Count -gt 0) {
            Write-Note "$($busy.Count) Claude session(s) are busy. Their current turn will be cut off."
        }
        Write-Host ''
        if ($DryRun) {
            Write-Step 'Dry run: nothing was ended or started'
            exit 0
        }
        if (-not $Yes) {
            $answer = Read-Host 'End the old dock and reopen these terminals in the new one? [y/N]'
            if ($answer -notmatch '^(y|yes)$') {
                Write-Note "Stopped. The new build stays staged in $appDir; run again with -SkipBuild."
                exit 1
            }
        }

        # Running inside one of the old dock's terminals, this script would end
        # with the old dock. Continue in a console window of its own instead.
        # Explorer starts it, so it is outside this process tree and job.
        $byId = @{}
        foreach ($p in Get-CimInstance Win32_Process) { $byId[[int]$p.ProcessId] = $p }
        if (Test-Descendant $PID $oldPid $byId) {
            $cmd = Join-Path $env:TEMP "claudedock-upgrade-$(Get-Date -Format 'yyyyMMdd-HHmmss').cmd"
            $flags = '-Yes'
            if ($DebugBuild) { $flags += ' -DebugBuild' }
            @(
                '@echo off',
                'title Claude Dock upgrade',
                "powershell -NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" $flags -UseStaged `"$appDir`"",
                'echo.',
                'echo This window closes in 60 seconds.',
                'timeout /t 60 >nul',
                'del "%~f0"'
            ) | Set-Content -LiteralPath $cmd -Encoding ASCII
            Start-Process -FilePath (Join-Path $env:WINDIR 'explorer.exe') -ArgumentList "`"$cmd`""
            Write-Step 'This shell runs in the old dock, so the upgrade continues in a new window'
            exit 0
        }

        Write-Step "Ending the old dock (pid $oldPid)"
        $oldDockPid = $oldPid
        Stop-OldDock $oldPid $terms
        Write-Step 'Starting the new build'
        Start-Process -FilePath (Join-Path $env:WINDIR 'explorer.exe') -ArgumentList "`"$newExe`""
        $migrated = $terms
    }
    'running' {
        $info = $before.Info
        Write-Step "Handing over from pid $($info.pid) ($($info.exe)), $($info.live_terminals) live terminal(s)"
        if ($info.pending_plans -gt 0) {
            Write-Note "$($info.pending_plans) plan approval(s) are waiting in the dock. They go back to each terminal's own prompt."
        }
        if ($DryRun) {
            Write-Step 'Dry run: nothing was handed over'
            exit 0
        }
        Start-Process -FilePath $newExe -ArgumentList '--takeover' -WorkingDirectory $appDir
    }
    'none' {
        if ($DryRun) {
            Write-Step 'Dry run: no dock is running; the new build would be started'
            exit 0
        }
        # Explorer starts the dock, so it runs outside this script's process
        # tree and job object, the same as a dock started by double-click.
        Write-Step 'No dock is running; starting the new build'
        Start-Process -FilePath (Join-Path $env:WINDIR 'explorer.exe') -ArgumentList "`"$newExe`""
    }
}

# 4. Wait for the new dock to answer from the installed exe.
$deadline = (Get-Date).AddSeconds(60)
$after = $null
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 500
    $now = Get-DockInfo 500
    if ($now.State -eq 'running' -and $now.Info.exe -ieq $newExe -and [int]$now.Info.pid -ne $oldDockPid) {
        $after = $now.Info
        break
    }
}
if ($null -eq $after) {
    throw "The new dock did not answer within 60 seconds. Check $dockDataDir\debug.log, where the old dock logs a line starting with 'takeover:' if it refused or failed the handover."
}
Write-Step "Running $($after.exe) as pid $($after.pid), terminal host $($after.pty_host_build)"
if ($null -ne $migrated) {
    if ($migrated.Count -gt 0) {
        Write-Step "Reopening $($migrated.Count) terminal(s)"
        Restore-Terminals $newCtl $migrated
    }
} elseif ($before.State -eq 'running') {
    $now = Get-DockInfo
    Write-Host "$($now.Info.live_terminals) live terminal(s), $($before.Info.live_terminals) before the upgrade."
    if ($now.Info.live_terminals -lt $before.Info.live_terminals) {
        Write-Note 'Fewer terminals are live than before. Check the dock.'
    }
}

# 5. Prune what the old dock ran from, and hosts that are no longer running.
# The old dock has almost always exited by now, because the new one waits up
# to 10 seconds for that before it starts. A file or folder that is still in
# use stays until a later run, and so does the tray setting of its exe.
$appRoot = Join-Path $root 'app'
Get-ChildItem -LiteralPath $appRoot -Filter '*.old-*' -File -ErrorAction SilentlyContinue |
    ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
# The app\<version>\ folders of docks installed before 2026-12-17.
Get-ChildItem -LiteralPath $appRoot -Directory -ErrorAction SilentlyContinue |
    ForEach-Object { Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction SilentlyContinue }
# Windows PowerShell's .NET can fail to list \\.\pipe\ when another program has
# a pipe whose name is not a valid path. The upgrade is done by now, so that
# only skips pruning the host folders.
$liveHosts = $null
try {
    $liveHosts = @([IO.Directory]::GetFiles('\\.\pipe\') |
        ForEach-Object { Split-Path -Leaf $_ } |
        Where-Object { $_.StartsWith($pipePrefix) } |
        ForEach-Object { $_.Substring($pipePrefix.Length) })
} catch {
    Write-Note "Could not list the running hosts ($($_.Exception.Message)); old host folders are kept."
}
$hostRoot = Join-Path $root 'host'
if ($null -ne $liveHosts -and (Test-Path $hostRoot)) {
    foreach ($dir in Get-ChildItem -LiteralPath $hostRoot -Directory) {
        if ($liveHosts -contains $dir.Name -or $dir.Name -eq $after.pty_host_build) { continue }
        Remove-Item -LiteralPath $dir.FullName -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 6. Tidy the Windows tray settings. Windows keeps one entry per exe path under
# HKCU\Control Panel\NotifyIconSettings, so each earlier install folder left an
# entry behind, and each shows in Settings as another "Claude Dock". The entry
# for the new exe appears once the new dock adds its tray icon. If an old
# entry showed its icon on the taskbar (IsPromoted = 1), the new entry gets
# the same setting, which Explorer applies at once. Explorer places it at the
# left end of the taskbar icons, because it reads the saved order only when it
# starts. Entries for exes that still exist are left alone. $previousExe is the
# exe of the dock that was replaced, if known: its entry decides the setting,
# and otherwise any old entry that showed its icon does.
function Update-TrayEntries([string]$exe, [string]$previousExe) {
    $key = 'HKCU:\Control Panel\NotifyIconSettings'
    if (-not (Test-Path $key)) { return }
    $prefix = "$appRoot\"
    $deadline = (Get-Date).AddSeconds(10)
    do {
        $entries = @(Get-ChildItem -LiteralPath $key -ErrorAction SilentlyContinue | ForEach-Object {
            $p = Get-ItemProperty -LiteralPath $_.PSPath
            [pscustomobject]@{ Path = $_.PSPath; Exe = $p.ExecutablePath; Promoted = $p.IsPromoted }
        })
        $current = $entries | Where-Object { $_.Exe -ieq $exe } | Select-Object -First 1
        if ($current) { break }
        Start-Sleep -Milliseconds 500
    } while ((Get-Date) -lt $deadline)
    $stale = @($entries | Where-Object {
        $_.Exe -and $_.Exe -ine $exe -and
        $_.Exe.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -and
        -not (Test-Path -LiteralPath $_.Exe)
    })
    if (-not $current) {
        # Deleting the old entries now would lose their setting, so keep them
        # for the next run to carry over.
        Write-Note "Windows has no tray setting for $exe yet, so the old ones are kept until the next upgrade."
        return
    }
    $previous = $stale | Where-Object { $previousExe -and $_.Exe -ieq $previousExe } | Select-Object -First 1
    $promote = if ($previous) { $previous.Promoted -eq 1 } else { [bool]($stale | Where-Object { $_.Promoted -eq 1 }) }
    if ($null -eq $current.Promoted -and $promote) {
        Set-ItemProperty -LiteralPath $current.Path -Name IsPromoted -Value 1 -Type DWord
        Write-Host 'The tray icon is shown on the taskbar, as before.'
    }
    foreach ($e in $stale) {
        Remove-Item -LiteralPath $e.Path -Recurse -Force -ErrorAction SilentlyContinue
    }
    if ($stale.Count -gt 0) {
        Write-Host "Removed $($stale.Count) tray setting(s) of earlier install folders."
    }
}
try {
    $previousExe = if ($before.State -eq 'running') { [string]$before.Info.exe } else { '' }
    Update-TrayEntries $after.exe $previousExe
} catch {
    Write-Note "Could not tidy the tray settings ($($_.Exception.Message)). The upgrade itself is done."
}

if (-not $DebugBuild -and $null -ne $migrated) {
    Write-Host ''
    Write-Host "The Claude hooks now run from $bin." -ForegroundColor Green
    Write-Host 'The dock will offer to update its Claude hooks once. Accept it.' -ForegroundColor Green
}
Write-Step 'Done'
