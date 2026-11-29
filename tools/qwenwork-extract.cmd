@echo off
setlocal
chcp 65001 >/dev/null
where node >/dev/null 2>/dev/null
if errorlevel 1 (
  echo [!] Node.js not found. Install Node 18+ first.
  pause
  exit /b 1
)
node "%~dp0qwenwork-extract.js" %*
if errorlevel 1 pause
exit /b %errorlevel%
