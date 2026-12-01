@echo off
setlocal
"%~dp0venv\Scripts\python.exe" "%~dp0dsh_trial.py" capture "%~dp0."
set "trialResult=%errorlevel%"
pause
exit /b %trialResult%
