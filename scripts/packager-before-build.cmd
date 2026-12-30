@echo off
REM cargo-packager 0.11.8 has no flag to skip before-packaging-command.
REM CI sets CARGO_PACKAGER_SKIP_BUILD=1 after package-windows.ps1 -SkipBuild
REM so the already-built release binaries are packed once. Local
REM `cargo packager` leaves the env unset and still builds.
if "%CARGO_PACKAGER_SKIP_BUILD%"=="1" (
  echo CARGO_PACKAGER_SKIP_BUILD=1: skipping cargo build
  exit /b 0
)
cargo build --release -p rusticdl -p rusticdl-native-host -p rusticdl-updater
exit /b %ERRORLEVEL%
