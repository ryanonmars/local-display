@echo off
setlocal DisableDelayedExpansion
pushd "%~dp0" || exit /b 1
set "ps=%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe"
"%ps%" -NoProfile -NonInteractive -Command "if (([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {exit 1}"
if errorlevel 1 (
    echo Start Install.cmd normally. Only driver changes require administrator approval.
    goto fail
)
echo Local Display - x64 Windows development kit
echo.
echo Close Local Display first. Save work and keep a physical display as primary.
echo Installation adds a signed VirtualDrivers adapter with four virtual monitors.
echo The monitors may briefly activate. Preparation saves them as inactive.
echo Existing VirtualDrivers installations are not supported by this kit.
echo.
echo   I   Install and prepare
echo   P   Prepare again after a restart or interrupted setup
echo   R   Remove the kit driver
echo   Q   Quit
"%SystemRoot%\System32\choice.exe" /C IPRQ /N /M "Choose I, P, R or Q "
if errorlevel 4 goto cancel
if errorlevel 3 goto remove
if errorlevel 2 goto prepare
if not errorlevel 1 goto cancel
set "action=Install"
goto elevate
:remove
set "action=Remove"
:elevate
"%ps%" -NoProfile -Command "$ErrorActionPreference='Stop'; $file=(Resolve-Path -LiteralPath '.\Setup-VDD.ps1').Path; $argsForSetup='-NoProfile -File '+[char]34+$file+[char]34+' -Action '+$env:action; $p=Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList $argsForSetup -Verb RunAs -PassThru -Wait; exit $p.ExitCode"
if "%errorlevel%"=="3010" (
    echo Restart Windows manually, then run Install.cmd again. Choose P after install or R after removal.
    goto fail
)
if errorlevel 1 (
    echo Setup did not complete. Check the Windows messages. Do not change security settings.
    goto fail
)
if "%action%"=="Remove" (
    echo Driver removed. You can still receive and mirror.
    goto success
)
:prepare
start "" /wait "%~dp0Local Display.exe" --prepare-vdd
if errorlevel 1 (
    echo Could not prepare the displays. Verify a physical display is primary and close active sessions.
    echo Choose P to retry or R to remove the dedicated adapter.
    goto fail
)
echo Ready. Open Local Display.exe normally and select Extend on a paired device.
:success
pause
:cancel
popd
exit /b 0
:fail
pause
popd
exit /b 1
