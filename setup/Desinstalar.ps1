# Desinstala Neko ScreenRecorder (solo el usuario actual).
# Se copia dentro de la carpeta de instalación como Desinstalar.ps1.

param(
    [string]$InstallDir = $PSScriptRoot,
    [switch]$Quiet
)

$ErrorActionPreference = 'Stop'

$AppName = 'Neko Screen Recorder'
$InstallDir = (Resolve-Path $InstallDir).Path

if (-not $Quiet) {
    Write-Host "Desinstalando $AppName de $InstallDir"
}

# La app no puede borrarse a sí misma: se detiene si está abierta.
Get-Process -Name 'neko-screen-recorder' -ErrorAction SilentlyContinue |
    ForEach-Object { $_.Kill(); $_.WaitForExit(5000) }
Start-Sleep -Milliseconds 300

# Acceso directo del menú Inicio.
$link = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\$AppName.lnk"
if (Test-Path $link) { Remove-Item $link -Force }

# Entrada de "Agregar o quitar programas".
$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\NekoScreenRecorder'
if (Test-Path $key) { Remove-Item $key -Recurse -Force }

# El resto de archivos se borra desde un proceso aparte, porque este script
# vive dentro de la carpeta que hay que eliminar.
$cmd = Join-Path $env:TEMP ("neko-desinstalar-{0}.cmd" -f [guid]::NewGuid())
$script:lines = @(
    '@echo off',
    'timeout /t 2 /nobreak >nul',
    ('rmdir /s /q "{0}"' -f $InstallDir),
    'del "%~f0" >nul'
)
Set-Content -Path $cmd -Value $lines -Encoding ASCII
Start-Process -FilePath $cmd -WindowStyle Hidden

if (-not $Quiet) {
    Write-Host 'Listo. La carpeta de instalación se eliminará en un par de segundos.' -ForegroundColor Green
}
