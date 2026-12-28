@echo off
rem Does the same as the script "workctl" next to it, for cmd and PowerShell.
setlocal
rem Not GIT_COMMON_DIR: Git would read that, here and in every program that workctl starts.
set "OWN_GIT_DIR="
for /f "delims=" %%i in ('git rev-parse --path-format^=absolute --git-common-dir 2^>nul') do set "OWN_GIT_DIR=%%i"
if not "%OWN_GIT_DIR%"=="" goto found
rem A checkout that Git cannot read is not the same as none. Acting on another one would mislead.
set "DIR=%CD%"
:search
if exist "%DIR%\.git" goto unreadable
for %%i in ("%DIR%\..") do set "PARENT=%%~fi"
if "%PARENT%"=="%DIR%" goto outside
set "DIR=%PARENT%"
goto search

:unreadable
git rev-parse --git-common-dir 1>&2
echo workctl: Git cannot read "%DIR%\.git". Repair it, or run this from another folder. 1>&2
exit /b 1

:outside
cd /d "%~dp0.."
for /f "delims=" %%i in ('git rev-parse --path-format^=absolute --git-common-dir') do set "OWN_GIT_DIR=%%i"
if not "%OWN_GIT_DIR%"=="" goto found
echo workctl: neither this folder nor "%CD%" is in a Git repository. Go to a checkout and run scripts\workctl there. 1>&2
exit /b 1

:found
set "OWN_GIT_DIR=%OWN_GIT_DIR:/=\%"
set "BIN=%OWN_GIT_DIR%\bin\workctl.exe"
if not exist "%BIN%" (
    echo workctl: there is no copy in "%OWN_GIT_DIR%\bin" yet. Run this in a checkout to build it: 1>&2
    echo   cargo run --locked --example self_install -- ^<target branch^> 1>&2
    exit /b 1
)
"%BIN%" %*
exit /b %ERRORLEVEL%
