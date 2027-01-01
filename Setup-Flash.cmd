@echo off
setlocal
cd /d "%~dp0" || exit /b 1
chcp 65001 >nul
".\setup\python\python.exe" -I -B -X utf8 ".\setup\setup_flash.py"
if errorlevel 1 (
  pause
  exit /b 1
)
