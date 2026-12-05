@echo off
rem Crea dist\NekoScreenRecorder (ejecutable + FFmpeg) listo para instalar o copiar.
rem Usa: Crear-Paquete.cmd -Build -Zip
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Crear-Paquete.ps1" %*
set "code=%ERRORLEVEL%"
if not "%code%"=="0" (
    echo.
    echo La creacion del paquete fallo con codigo %code%.
)
pause
