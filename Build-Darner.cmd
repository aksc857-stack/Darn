@echo off
rem One-click build and launch for Darner. ASCII only.
rem Double-click: builds target\release\darner.exe and starts the game.
rem Finds game_scarlett_master.exe via DARNER_GAME_DIR, darner.toml, game_dir.txt,
rem beside darner.exe, ..\game / ..\Game, or asks once and saves to darner.toml.
rem
rem Optional arguments:
rem   Build-Darner.cmd build   build target\release\darner.exe only (no launch)
rem   Build-Darner.cmd fast    build without LTO (target\fast\darner.exe) and launch
rem   Build-Darner.cmd diag    build diagnostics profile (target\diag\darner.exe) and launch
rem   Build-Darner.cmd check   run clippy, tests, and asset policy checks
setlocal EnableExtensions DisableDelayedExpansion

pushd "%~dp0" >nul 2>nul || (
  echo Failed to switch to repository folder: %~dp0
  pause
  exit /b 1
)

if exist "%USERPROFILE%\.cargo\bin\cargo.exe" set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
where cargo >nul 2>nul || (
  echo Rust/Cargo was not found on PATH.
  echo Install Rust via rustup ^(https://rustup.rs/^) and reopen this script.
  popd
  pause
  exit /b 1
)

set "ARG=%~1"
set "PROFILE=release"
set "LAUNCH=1"
set "EXTRA_FLAGS="

if /i "%ARG%"=="build" (
  set "LAUNCH=0"
) else if /i "%ARG%"=="fast" (
  set "PROFILE=fast"
) else if /i "%ARG%"=="diag" (
  set "PROFILE=diag"
  set "EXTRA_FLAGS=--features diagnostics"
) else if /i "%ARG%"=="check" (
  goto :run_checks
) else if not "%ARG%"=="" (
  echo Unknown option: %ARG%
  echo Usage: Build-Darner.cmd [build^|fast^|diag^|check]
  popd
  pause
  exit /b 2
)

echo ================================================
echo   Building Darner (%PROFILE% profile)
echo ================================================
if /i "%PROFILE%"=="release" (
  cargo build --release --locked -p darner
) else (
  cargo build --profile %PROFILE% --locked -p darner %EXTRA_FLAGS%
)
if errorlevel 1 (
  echo.
  echo Build failed with exit code %errorlevel%.
  popd
  pause
  exit /b 1
)

set "BIN_EXE=%~dp0target\%PROFILE%\darner.exe"
if not exist "%BIN_EXE%" (
  echo.
  echo Build finished, but %BIN_EXE% was not found.
  popd
  pause
  exit /b 1
)

echo.
echo Build succeeded: %BIN_EXE%

if "%LAUNCH%"=="0" (
  popd
  pause
  exit /b 0
)

call :find_game_exe
if errorlevel 1 (
  popd
  pause
  exit /b 2
)

echo Launching %GAME_EXE% ...
echo.
"%BIN_EXE%" play "%GAME_EXE%"
set "RC=%errorlevel%"
popd
if not "%RC%"=="0" (
  echo.
  echo Darner exited with code %RC%.
  pause
)
exit /b %RC%

:find_game_exe
set "GAME_EXE="
set "GAME_DIR="

if defined DARNER_GAME_DIR call :try_game_path "%DARNER_GAME_DIR%"
if defined GAME_EXE exit /b 0

if exist "%~dp0darner.toml" (
  for /f "usebackq tokens=1,* delims==" %%A in ("%~dp0darner.toml") do (
    if not defined GAME_EXE call :check_toml_line "%%A" "%%B"
  )
)
if defined GAME_EXE exit /b 0

set "TXT_DIR="
if exist "%~dp0game_dir.txt" (
  set /p TXT_DIR=<"%~dp0game_dir.txt"
)
if defined TXT_DIR call :try_game_path "%TXT_DIR%"
if defined GAME_EXE exit /b 0

call :try_game_path "%~dp0target\%PROFILE%\game_scarlett_master.exe"
if defined GAME_EXE exit /b 0
call :try_game_path "%~dp0..\game"
if defined GAME_EXE exit /b 0
call :try_game_path "%~dp0..\Game"
if defined GAME_EXE exit /b 0

echo.
echo Could not locate game_scarlett_master.exe automatically.
set "USER_INPUT="
set /p "USER_INPUT=Enter or drop your game folder (or game_scarlett_master.exe path): "
call :try_game_path "%USER_INPUT%"
if not defined GAME_EXE (
  echo.
  echo game_scarlett_master.exe was not found at: %USER_INPUT%
  exit /b 1
)

set "GAME_DIR_CHECK=%GAME_DIR:'=%"
if not "%GAME_DIR_CHECK%"=="%GAME_DIR%" (
  echo.
  echo Note: path contains a single quote, so it was not saved to darner.toml.
  echo Set DARNER_GAME_DIR or add a double-quoted game_dir in darner.toml to skip this prompt.
  exit /b 0
)
if exist "%~dp0darner.toml" (
  echo.
  echo Note: darner.toml already exists without a valid game_dir, so this path was not saved.
  echo Add game_dir = '%GAME_DIR%' under [paths] in darner.toml or set DARNER_GAME_DIR to skip this prompt.
  exit /b 0
)
> "%~dp0darner.toml" (
  echo [paths]
  echo game_dir = '%GAME_DIR%'
  echo test_titles = []
)
echo Saved game_dir to darner.toml for future launches.
exit /b 0

:check_toml_line
set "K=%~1"
set "K=%K: =%"
if /i not "%K%"=="game_dir" exit /b 0
set "V=%~2"
if "%V%"=="" exit /b 0
for /f "tokens=1 delims=#" %%C in ("%V%") do set "V=%%C"
for /f "tokens=* delims= " %%V in ("%V%") do set "V=%%V"
if "%V%"=="" exit /b 0
if "%V:~0,1%"=="'" (
  for /f "tokens=1 delims='" %%Q in ("%V%") do set "V=%%Q"
) else (
  set "V=%V:"=%"
  call :rtrim
)
call :try_game_path "%V%"
exit /b 0

:rtrim
if "%V%"=="" exit /b 0
if "%V:~-1%"==" " (
  set "V=%V:~0,-1%"
  goto :rtrim
)
exit /b 0

:try_game_path
set "P=%~1"
if "%P%"=="" exit /b 0
set "P=%P:"=%"
if "%P:~-1%"=="\" if not "%P:~-2%"==":\" set "P=%P:~0,-1%"
if exist "%P%\game_scarlett_master.exe" (
  call :set_game_exe "%P%\game_scarlett_master.exe"
  exit /b 0
)
if /i "%P:~-24%"=="game_scarlett_master.exe" if exist "%P%" (
  call :set_game_exe "%P%"
)
exit /b 0

:set_game_exe
set "GAME_EXE=%~1"
for %%F in ("%~1") do set "GAME_DIR=%%~dpF"
if "%GAME_DIR:~-1%"=="\" if not "%GAME_DIR:~-2%"==":\" set "GAME_DIR=%GAME_DIR:~0,-1%"
exit /b 0

:run_checks
echo ================================================
echo   Running Darner CI gates + asset policy
echo ================================================
cargo clippy --workspace --all-targets --locked -- -D warnings || goto :check_fail
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings || goto :check_fail
cargo test --workspace --locked || goto :check_fail
cargo xtask policy || goto :check_fail
echo.
echo All checks passed.
popd
pause
exit /b 0

:check_fail
set "RC=%errorlevel%"
echo.
echo Check failed with exit code %RC%.
popd
pause
exit /b %RC%
