@echo off
REM One-click build: compile Release binaries and pack the Windows installer zip.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build_installer.ps1" %*
if %ERRORLEVEL% NEQ 0 (
  echo.
  echo [FAILED] Build failed. See the messages above.
  pause
  exit /b %ERRORLEVEL%
)
echo.
echo [DONE] Installer package completed. Check the release\ folder.
pause
