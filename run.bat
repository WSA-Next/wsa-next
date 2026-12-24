@echo off
setlocal EnableExtensions EnableDelayedExpansion
cd /d "%~dp0"
rem Runs src\wsanext.rs (default) through rust-script - no cargo build step here.
rem Loads MSVC + Windows SDK env first: cargo's link.exe needs both to build.
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
set "CARGO_TARGET_DIR="
set "SCRIPT=%~1"
if not defined SCRIPT set "SCRIPT=src\wsanext.rs"
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
set "KITSROOT=%ProgramFiles(x86)%\Windows Kits\10"
set "KITSLIB=%ProgramFiles(x86)%\Windows Kits\10\Lib"

rem --- MSVC environment (link.exe) ---------------------------------------
if not defined VCToolsInstallDir (
    set "VCVARS="
    if exist "!VSWHERE!" (
        for /f "usebackq delims=" %%P in (`"!VSWHERE!" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do (
            if exist "%%P\VC\Auxiliary\Build\vcvars64.bat" set "VCVARS=%%P\VC\Auxiliary\Build\vcvars64.bat"
        )
    )
    if not defined VCVARS for %%E in (BuildTools Community Professional Enterprise) do (
        if exist "!ProgramFiles(x86)!\Microsoft Visual Studio\2022\%%E\VC\Auxiliary\Build\vcvars64.bat" set "VCVARS=!ProgramFiles(x86)!\Microsoft Visual Studio\2022\%%E\VC\Auxiliary\Build\vcvars64.bat"
        if exist "!ProgramFiles!\Microsoft Visual Studio\2022\%%E\VC\Auxiliary\Build\vcvars64.bat" set "VCVARS=!ProgramFiles!\Microsoft Visual Studio\2022\%%E\VC\Auxiliary\Build\vcvars64.bat"
    )
    if not defined VCVARS (
        echo Visual Studio 2022 Build Tools not found - cargo cannot link.
        pause
        exit /b 1
    )
    call "!VCVARS!" >nul 2>nul
    where link.exe >nul 2>nul
    if errorlevel 1 (
        echo link.exe missing after loading: !VCVARS!
        pause
        exit /b 1
    )
)

rem --- Windows SDK lib/include (vcvars misses the Kits on this machine) ---
rem Same fix build.ps1 applies: newest SDK with um\x64\kernel32.lib wins.
set "SDKVER="
if exist "!KITSLIB!" (
    for /f "delims=" %%V in ('dir /b /o-n "!KITSLIB!" 2^>nul') do (
        if not defined SDKVER if exist "!KITSLIB!\%%V\um\x64\kernel32.lib" set "SDKVER=%%V"
    )
)
if not defined SDKVER (
    echo Windows 10/11 SDK not found - cargo cannot link.
    pause
    exit /b 1
)
set "LIB=!KITSLIB!\!SDKVER!\um\x64;!KITSLIB!\!SDKVER!\ucrt\x64;!LIB!"
set "INCLUDE=!KITSROOT!\Include\!SDKVER!\um;!KITSROOT!\Include\!SDKVER!\ucrt;!KITSROOT!\Include\!SDKVER!\shared;!INCLUDE!"

if not exist "%SCRIPT%" (
    echo Script not found: %SCRIPT%
    pause
    exit /b 1
)
where rust-script >nul 2>nul
if errorlevel 1 (
    echo rust-script not found - installing one-time with cargo...
    cargo install rust-script
    if errorlevel 1 (
        echo rust-script install failed. Check cargo and network.
        pause
        exit /b 1
    )
)
rem --- version info & build paths (build -> patch -> launch) --------------
for %%F in ("%SCRIPT%") do set "STEM=%%~nF"
set "BINDIR=%LOCALAPPDATA%\rust-script\binaries\release"
set "PATCH_BAT=%~dp0scripts\patch-exe.bat"

echo Building %SCRIPT% (first run compiles, later runs use the cache)...
set "PKG="
for /f "usebackq delims=" %%P in (`rust-script -p "%SCRIPT%"`) do set "PKG=%%P"
if not defined PKG (
    echo Failed to generate Cargo package for %SCRIPT%.
    pause
    exit /b 1
)
if not exist "!PKG!\Cargo.toml" (
    echo Generated Cargo.toml not found: !PKG!\Cargo.toml
    pause
    exit /b 1
)

set "WSA_PKG=!PKG!"
set "STATIC_BIN="
if /I "!STEM!"=="wsanext" set "STATIC_BIN=WSNXTest"

if defined STATIC_BIN (
    set "WSA_STATIC_BIN=!STATIC_BIN!"
    powershell -NoProfile -Command "$p = Join-Path $env:WSA_PKG 'Cargo.toml'; $t = Get-Content -LiteralPath $p -Raw; $u = [regex]::Replace($t, '(\[\[bin\]\][\s\S]*?name\s*=\s*)[\x22\x27][^\x22\x27]+[\x22\x27]', ('$' + '{1}\"' + $env:WSA_STATIC_BIN + '\"'), 1); if ($u -ne $t) { Set-Content -LiteralPath $p -Value $u -NoNewline }"
    if errorlevel 1 (
        echo Failed to set static binary name in: !PKG!\Cargo.toml
        pause
        exit /b 1
    )
    set "BIN_NAME=!STATIC_BIN!"
) else (
    set "BIN_NAME="
    for /f "usebackq delims=" %%B in (`powershell -NoProfile -Command "$t = Get-Content -LiteralPath (Join-Path $env:WSA_PKG 'Cargo.toml') -Raw; if ($t -match '\[\[bin\]\][\s\S]*?name\s*=\s*[\x22\x27]([^\x22\x27]+)[\x22\x27]') { $matches[1] }"`) do set "BIN_NAME=%%B"
)
if not defined BIN_NAME (
    echo Failed to read binary name from: !PKG!\Cargo.toml
    pause
    exit /b 1
)

rem Reuse rust-script's cache directory so dependencies stay cached.
set "CARGO_TARGET_DIR=%LOCALAPPDATA%\rust-script\binaries"
cargo build --release --manifest-path "!PKG!\Cargo.toml"
if errorlevel 1 (
    echo Build failed.
    pause
    exit /b 1
)

set "TARGET_EXE=%BINDIR%\!BIN_NAME!.exe"
if not exist "!TARGET_EXE!" (
    echo Built executable not found: !TARGET_EXE!
    pause
    exit /b 1
)

rem --- patch icon + version info via scripts\patch-exe.bat BEFORE launch --
if exist "%PATCH_BAT%" (
    echo Patching !TARGET_EXE!...
    call "%PATCH_BAT%" "!TARGET_EXE!"
    if errorlevel 1 (
        echo Patch failed. Aborting launch.
        pause
        exit /b 1
    )
    set "WSA_EXE=!TARGET_EXE!"
    powershell -NoProfile -Command "try { (Get-Item -LiteralPath $env:WSA_EXE).CreationTime = Get-Date } catch {}"
)

rem --- Authenticode sign with the local Cyber Buddy certificate --------
set "SIGN_BAT=%~dp0scripts\sign-exe.bat"
if exist "%SIGN_BAT%" (
    echo Signing !TARGET_EXE!...
    call "%SIGN_BAT%" "!TARGET_EXE!"
    if errorlevel 1 echo [WARN] Signing failed - launching unsigned.
)

rem --- launch the patched executable --------------------------------------
set "CARGO_TARGET_DIR="
echo Launching !TARGET_EXE!...
"!TARGET_EXE!"
if errorlevel 1 (
    echo Run failed.
    pause
    exit /b 1
)
endlocal
exit /b 0
