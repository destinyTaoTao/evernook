@echo off
setlocal
"%~dp0venv\Scripts\evernook.exe" inbox "%~dp0memory"
set "trialResult=%errorlevel%"
pause
exit /b %trialResult%
