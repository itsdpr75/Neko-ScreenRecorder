@echo off
rem Instala Neko ScreenRecorder junto con FFmpeg (ffmpeg.exe / ffprobe.exe).
rem Se puede ejecutar desde esta carpeta o desde el paquete dist\NekoScreenRecorder.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Instalar.ps1" %*
set "code=%ERRORLEVEL%"
if not "%code%"=="0" (
    echo.
    echo La instalacion fallo con codigo %code%.
    pause
)
