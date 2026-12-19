@echo off
setlocal
python -I -B -X utf8 "%~dp0install.py"
set "result=%errorlevel%"
if not "%result%"=="0" echo See the message above. The installer requires standard Python 3.14 x64 and a new directory.
pause
exit /b %result%
