@echo off
rem Double-click to install Wallpaper Manager for yourself. Options are passed on to install.ps1.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
if errorlevel 1 pause
