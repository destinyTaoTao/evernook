@echo off
setlocal
"%~dp0venv\Scripts\evernook.exe" watch "%~dp0memory" --jobs
set "trialResult=%errorlevel%"
if not "%trialResult%"=="0" pause
exit /b %trialResult%
