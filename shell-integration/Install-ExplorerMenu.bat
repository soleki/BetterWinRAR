@echo off
rem Double-click to install the BetterWinRAR Explorer right-click menu.
rem (Easier: in BetterWinRAR itself, Settings -> Explorer integration -> Install.)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0Install-ExplorerMenu.ps1" %*
echo.
pause
