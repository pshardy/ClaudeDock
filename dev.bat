@echo off
REM ============================================================
REM  ClaudeDock - dev launcher
REM  Double-click (or run from a terminal) to:
REM    1. open a window that tails the session-watcher log
REM    2. start the Tauri dev build (Vite + Rust, with HMR)
REM
REM  The panel opens, with a tray icon beside it - left-click
REM  the icon to toggle the panel. Close the dev console or press
REM  Ctrl+C to stop.
REM ============================================================

setlocal
cd /d "%~dp0"

REM A debug build uses the identifier com.claudedock.devbuild (see
REM src-tauri/src/devbuild.rs), so it can run beside the release build.
set "LOGFILE=%APPDATA%\com.claudedock.devbuild\debug.log"

echo Starting ClaudeDock dev build...
echo Watcher log: %LOGFILE%
echo.

REM Tail the detection log in a separate window (waits for the
REM file to appear on first run). Closes when you close it.
start "ClaudeDock Log" powershell -NoExit -Command "$f='%LOGFILE%'; while (-not (Test-Path $f)) { Start-Sleep -Milliseconds 300 }; Get-Content -Wait $f"

REM Build every binary first. `tauri dev` rebuilds only the app, so a stale
REM debug claude-dock-ctl or claude-dock-hook could still use the release pipe.
call cargo build --manifest-path src-tauri\Cargo.toml --bins
if errorlevel 1 exit /b 1

REM Run the app. This blocks until you stop it (Ctrl+C).
call pnpm tauri dev

endlocal
