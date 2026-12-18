@echo off
setlocal
title ClaudeDock release build and upgrade

REM Build ClaudeDock in RELEASE mode and replace the running dock with it,
REM without closing its terminals.
REM   - The dock's shells run in a separate process (the PTY host), so only the
REM     dock's own process is replaced. Claude sessions keep running.
REM   - The build is installed as %LOCALAPPDATA%\ClaudeDock\app\claudedock.exe,
REM     so nothing runs from src-tauri\target and nothing has to be stopped
REM     before the build. The path never changes, so Windows keeps the tray
REM     icon where you put it.
REM   - The first time, the running dock is an older build whose shells live
REM     inside it. The script then lists its terminals, asks once, ends it, and
REM     reopens each terminal in the new dock. Claude sessions continue with
REM     `claude --resume`. Pass -Yes to skip the question, -DryRun to only see
REM     the list.
REM   - The work is done by scripts\upgrade-release.ps1, which documents every
REM     step. Arguments are passed through, for example -SkipBuild.
REM
REM Run by double-clicking, or from a terminal: build-and-run.bat

cd /d "%~dp0"

powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\upgrade-release.ps1" %*
if errorlevel 1 (
  echo.
  echo UPGRADE STOPPED ^- see the output above.
  pause
  exit /b 1
)
endlocal
