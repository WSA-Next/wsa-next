@echo off
setlocal EnableDelayedExpansion
cd /d "%~dp0"
set "ARGS="
set "OWN="
for %%A in (%*) do (
    if /I "%%~A"=="--own-setup" (set "ARGS=!ARGS! -OwnSetup" & set "OWN=1")
    if /I "%%~A"=="-OwnSetup"   (set "ARGS=!ARGS! -OwnSetup" & set "OWN=1")
    if /I "%%~A"=="--nsi-setup" set "ARGS=!ARGS! -NsiSetup"
    if /I "%%~A"=="-NsiSetup"   set "ARGS=!ARGS! -NsiSetup"
    if /I "%%~A"=="--online"    set "ARGS=!ARGS! -Online"
    if /I "%%~A"=="-Online"     set "ARGS=!ARGS! -Online"
    if /I "%%~A"=="--debug"     set "ARGS=!ARGS! -DebugBuild"
    if /I "%%~A"=="-DebugBuild" set "ARGS=!ARGS! -DebugBuild"
)
powershell -NoProfile -ExecutionPolicy Bypass -File "scripts\build.ps1"%ARGS%
if errorlevel 1 (
    echo Build failed.
    pause
    exit /b 1
)
echo.
echo   App    : dist\WSA Next\
echo   Payload: dist\WSA Next.7z
echo   NSI    : dist\WSA Next NSI Setup.exe
if defined OWN echo   Own    : dist\WSA Next Setup.exe
endlocal
