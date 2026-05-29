@echo off
setlocal
title ClaudeDock release build and run

REM Build ClaudeDock in RELEASE mode and launch it.
REM   - Embeds the frontend (no Vite / localhost:1420, no dev terminal).
REM   - Release binary is GUI-subsystem, so no console window appears.
REM   - Uses --no-bundle (fast: just the exe, no MSI/NSIS installer).
REM     To also produce installers, remove --no-bundle below.
REM
REM Run by double-clicking, or from a terminal: build-and-run.bat

REM Always operate from this script's folder (the repo root).
cd /d "%~dp0"

set "EXE=src-tauri\target\release\claudedock.exe"

echo === Stopping any running ClaudeDock (release exe is locked while running) ===
taskkill /IM claudedock.exe /F >nul 2>&1

echo === Building release (this can take a few minutes the first time) ===
call pnpm tauri build --no-bundle
if errorlevel 1 (
  echo.
  echo BUILD FAILED ^- see the output above.
  pause
  exit /b 1
)

if not exist "%EXE%" (
  echo.
  echo Build succeeded but "%EXE%" was not found ^- check the build output.
  pause
  exit /b 1
)

echo === Launching ClaudeDock ===
start "" "%EXE%"
echo.
echo ClaudeDock is starting in the system tray (left-click the tray icon to show the panel).
endlocal
