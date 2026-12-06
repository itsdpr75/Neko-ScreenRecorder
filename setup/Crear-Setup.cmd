@echo off
rem Genera dist\NekoScreenRecorder-1.4.0-Setup.exe (necesita Inno Setup 6.6+).
rem Uso: Crear-Setup.cmd        (usa lo ya compilado)
rem      Crear-Setup.cmd -Build (compila antes con cargo)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Crear-Paquete.ps1" -Setup %*
set "code=%ERRORLEVEL%"
if not "%code%"=="0" (
    echo.
    echo La creacion del instalador fallo con codigo %code%.
)
pause
