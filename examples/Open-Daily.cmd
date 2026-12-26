@echo off
setlocal
"%~dp0venv\Scripts\python.exe" -I -B -X utf8 "%~dp0trial_daily.py"
set "trialResult=%errorlevel%"
if not "%trialResult%"=="0" pause
exit /b %trialResult%
