@echo off
setlocal
cd /d "%~dp0"
set "mode=%~1"
if "%mode%"=="" set "mode=720"
if "%mode%"=="720" (
    set "width=1280"
    set "height=720"
) else if "%mode%"=="1080" (
    set "width=1920"
    set "height=1080"
) else if "%mode%"=="1440" (
    set "width=2560"
    set "height=1440"
) else (
    echo Usage: %~nx0 720 ^| 1080 ^| 1440
    exit /b 2
)
set "fixture=bench\%mode%p60.h264"
if not exist "%fixture%" (
    echo The benchmark fixture is missing. Run from the extracted portable ZIP.
    exit /b 2
)
set "report=%CD%\receiver-bench-%mode%p60-%RANDOM%.diag"
> "%report%" echo Local Display receiver benchmark %mode%p60
echo Keep receiver windows visible until each stage closes on its own.
echo Writing "%report%"
call :measure detailed
call :measure basic --basic
echo Report saved. Review any reported errors before comparing results.
exit /b

:measure
>> "%report%" echo.
>> "%report%" echo %~1 timing
echo Running %~1 timing
>> "%report%" 2>&1 windows-probe.exe --bench decode %width% %height% 60 15 "%fixture%" %~2
if errorlevel 1 >> "%report%" echo Decode stage failed.
>> "%report%" 2>&1 windows-probe.exe --bench render %width% %height% 60 15 %~2
if errorlevel 1 >> "%report%" echo Render stage failed.
>> "%report%" 2>&1 windows-probe.exe --bench combined %width% %height% 60 15 "%fixture%" %~2
if errorlevel 1 >> "%report%" echo Combined stage failed.
exit /b
