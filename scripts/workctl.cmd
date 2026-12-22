@echo off
setlocal
for /f "delims=" %%i in ('git rev-parse --path-format^=absolute --git-common-dir 2^>nul') do set "GIT_COMMON_DIR=%%i"
if "%GIT_COMMON_DIR%"=="" (
    echo workctl: must be run inside a Git repository 1>&2
    exit /b 1
)
set "GIT_COMMON_DIR=%GIT_COMMON_DIR:/=\%"
set "BIN=%GIT_COMMON_DIR%\bin\workctl.exe"
if not exist "%BIN%" set "BIN=%GIT_COMMON_DIR%\bin\workctl"
if not exist "%BIN%" (
    echo workctl: binary not found at "%GIT_COMMON_DIR%\bin\workctl(.exe)". Build and install it first. 1>&2
    exit /b 1
)
"%BIN%" %*
exit /b %ERRORLEVEL%
