@echo off
setlocal
cd /d "%~dp0"
if not exist "rust\target\cpui\release\WinCenter-CPUI.exe" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "rust\build.ps1"
    if errorlevel 1 (
        pause
        exit /b 1
    )
)
start "" "rust\target\cpui\release\WinCenter-CPUI.exe" %*
