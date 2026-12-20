@echo off
setlocal DisableDelayedExpansion
if not exist "%~dp0Install.exe" (
    echo Missing Install.exe. Extract the entire corrected ZIP to a new folder.
    pause
    exit /b 1
)
"%~dp0Install.exe"
set "result=%errorlevel%"
if not "%result%"=="0" (
    echo Local Display setup exited with code %result%.
    echo Setup logs are under "%LOCALAPPDATA%\Local Display\Setup Logs".
    pause
)
exit /b %result%
