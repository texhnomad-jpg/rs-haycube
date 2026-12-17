@echo off
setlocal
rem Drag .scube, .sugarcube.json, or .haybale.json files onto this .bat to unpack/undo them.

"%~dp0haycube.exe" --undo %*
if errorlevel 1 (
    echo.
    echo Something went wrong.
    pause
) else (
    timeout /t 2 >nul
)
