@echo off
rem Optional, once: translates every shader of the game ahead of time, so the
rem first play does not stop to translate them. Takes a few minutes and uses
rem every core. Run it from the game's folder, like victory-play.cmd.
setlocal
if not exist "%~dp0victory.exe" (
    echo victory.exe is not in this folder.
    pause
    exit /b 1
)
call "%~dp0victory-settings.cmd"
pushd "%~dp0"
"%~dp0victory.exe" shaders
popd
echo Done. Now run victory-play.cmd.
pause
endlocal
