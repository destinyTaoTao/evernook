@echo off
setlocal
title EverNook
if not exist "%~dp0venv\Scripts\python.exe" (
    echo Run Install.cmd first. Open the launcher in the new installation directory.
    pause
    exit /b 1
)
set "options="
if /I "%~1"=="--no-open" set "options=--no-open"
"%~dp0venv\Scripts\python.exe" -I -B -X utf8 -m evernook.cli local "%~dp0memory" %options%
set "result=%errorlevel%"
if not "%result%"=="0" if not "%result%"=="130" pause
exit /b %result%
