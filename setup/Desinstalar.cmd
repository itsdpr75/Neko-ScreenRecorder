@echo off
rem Desinstala Neko ScreenRecorder (accesos directos, registro y carpeta).
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Desinstalar.ps1" %*
set "code=%ERRORLEVEL%"
if not "%code%"=="0" (
    echo.
    echo La desinstalacion fallo con codigo %code%.
    pause
)
