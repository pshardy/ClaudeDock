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

set "LOGFILE=%APPDATA%\com.claudedock.dev\debug.log"

echo Starting ClaudeDock dev build...
echo Watcher log: %LOGFILE%
echo.

REM Tail the detection log in a separate window (waits for the
REM file to appear on first run). Closes when you close it.
start "ClaudeDock Log" powershell -NoExit -Command "$f='%LOGFILE%'; while (-not (Test-Path $f)) { Start-Sleep -Milliseconds 300 }; Get-Content -Wait $f"

REM Run the app. This blocks until you stop it (Ctrl+C).
call pnpm tauri dev

endlocal
