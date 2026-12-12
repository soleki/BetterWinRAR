@echo off
rem Double-click to remove the BetterWinRAR Explorer right-click menu.
rem (Easier: in BetterWinRAR itself, Settings -> Explorer integration -> Remove.)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0Uninstall-ExplorerMenu.ps1" %*
echo.
pause
