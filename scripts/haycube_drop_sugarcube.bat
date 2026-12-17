@echo off
setlocal
rem Drag text/script/config files or folders onto this .bat to pack them into Sugarcubes (.scube + .sugarcube.json).
rem Add --send2trash to move processed originals to the Recycle Bin.
set "OPTS=--mode sugarcube --max-files 300 --max-mib 8"

"%~dp0haycube.exe" %OPTS% %*
if errorlevel 1 (
    echo.
    echo Something went wrong.
    pause
) else (
    timeout /t 2 >nul
)
