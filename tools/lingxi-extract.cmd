@echo off
setlocal
chcp 65001 >nul
set "PY=py -3"
where py >nul 2>nul
if errorlevel 1 (
  where python >nul 2>nul
  if errorlevel 1 (
    echo [!] Python not found. Install Python 3.10+ and frida ^(pip install frida^).
    pause
    exit /b 1
  )
  set "PY=python"
)
%PY% "%~dp0lingxi-extract.py" %*
if errorlevel 1 pause
exit /b %errorlevel%
