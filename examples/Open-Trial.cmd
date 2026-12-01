@echo off
setlocal
"%~dp0venv\Scripts\python.exe" "%~dp0dsh_trial.py" chat "%~dp0."
set "trialResult=%errorlevel%"
if not "%trialResult%"=="0" pause
exit /b %trialResult%
