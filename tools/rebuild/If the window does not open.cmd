@echo off
rem The same work as "BareMetal VI Rebuild.exe", with questions in a text window. Only needed when the window makes trouble.
title BareMetal VI Rebuild
set PYTHONHOME=
set PYTHONPATH=
set PYTHONNOUSERSITE=1
set REBUILD_WINDOW=1
if not exist "%~dp0tools\python\python.exe" (
  echo The folder "tools" is not beside this file. Copy the whole folder "BareMetal VI rebuild", with everything in it.
  echo Did you open it inside a .zip? Then unpack the whole .zip first: right-click it, "Extract All".
  pause
  exit /b 1
)
"%~dp0tools\python\python.exe" -B "%~dp0tools\whole.py" %*
rem 0, 1 and 2 are the program's own ends, and it waited for Enter then. Anything else: it could not even start, or was ended.
if %errorlevel% geq 0 if %errorlevel% leq 2 exit /b %errorlevel%
echo.
echo The program did not start or was ended from outside (%errorlevel%). It needs Windows 10 or 11, 64 bit. Start it again.
echo If that does not help, copy the whole folder "BareMetal VI rebuild" again from where you have a second one.
pause
exit /b 1
