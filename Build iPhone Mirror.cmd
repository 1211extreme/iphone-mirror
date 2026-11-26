@echo off
setlocal
cd /d "%~dp0"
if exist "%~dp0.tools\cargo\bin\cargo.exe" (
    set "RUSTUP_HOME=%~dp0.tools\rustup"
    set "CARGO_HOME=%~dp0.tools\cargo"
    set "PATH=%~dp0.tools\cargo\bin;%PATH%"
)
if not defined VCToolsInstallDir (
    for /f "usebackq delims=" %%D in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do call "%%D\VC\Auxiliary\Build\vcvars64.bat"
    if not defined VCToolsInstallDir if exist "%ProgramFiles(x86)%\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" call "%ProgramFiles(x86)%\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
    if errorlevel 1 exit /b 1
)
cargo build --release --locked --target-dir "%~dp0target" %*
if errorlevel 1 exit /b 1
if "%IPHONE_MIRROR_BUILD_ONLY%"=="1" exit /b 0
copy /y "target\release\iphone-mirror.exe" "iPhone Mirror.exe" >nul
if errorlevel 1 (
    echo Close iPhone Mirror before replacing its executable.
    exit /b 1
)
