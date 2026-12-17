@echo off
setlocal
rem Drag files or folders onto this .bat to pack images into Haybales and text/tiny files into Sugarcubes.
rem Add --send2trash to OPTS below if you want processed originals moved to the Recycle Bin.
set "OPTS=--mode auto --grid 5x5"

"%~dp0haycube.exe" %OPTS% %*
if errorlevel 1 (
    echo.
    echo Something went wrong.
    pause
) else (
    timeout /t 2 >nul
)
