@echo off
setlocal
rem Drag image files or folders onto this .bat for 10x10 256x256 cropped AVIF Haybale grids.
rem Add --send2trash to move processed originals to the Recycle Bin.
set "OPTS=--mode haybale --grid 10x10 --size 256 --crop --quality 50"

"%~dp0haycube.exe" %OPTS% %*
if errorlevel 1 (
    echo.
    echo Something went wrong.
    pause
) else (
    timeout /t 2 >nul
)
