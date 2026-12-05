# Instala Neko ScreenRecorder en el sistema (solo para el usuario actual).
#
# Uso normal: doble clic en Instalar.cmd (o ejecutar este .ps1 sin argumentos).
# Instala en %LOCALAPPDATA%\Programs\NekoScreenRecorder, junto con ffmpeg.exe y
# ffprobe.exe, crea el acceso directo del menú Inicio y registra la entrada de
# "Agregar o quitar programas". No necesita permisos de administrador.

param(
    [string]$Source,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\NekoScreenRecorder'),
    [switch]$NoShortcut,
    [switch]$NoRegistry
)

$ErrorActionPreference = 'Stop'

$AppName = 'Neko Screen Recorder'
$ExeName = 'neko-screen-recorder.exe'
$Version = '1.0.0'
$Tools = @('ffmpeg.exe', 'ffprobe.exe')

# --- 1) Localizar los archivos a instalar ---------------------------------
if (-not $Source) {
    $candidates = @(
        $PSScriptRoot,
        (Join-Path $PSScriptRoot '..\dist\NekoScreenRecorder'),
        (Join-Path $PSScriptRoot '..\target\release')
    )
    $Source = $candidates | Where-Object { Test-Path (Join-Path $_ $ExeName) } | Select-Object -First 1
    if (-not $Source) {
        throw "No encuentro $ExeName. Pasa la carpeta con -Source o genera el paquete con setup\package.ps1."
    }
}
$Source = (Resolve-Path $Source).Path

$missing = @($Tools | Where-Object { -not (Test-Path (Join-Path $Source $_)) })
if ($missing.Count -gt 0) {
    throw "Faltan $($missing -join ', ') en $Source. Sin FFmpeg junto al ejecutable la app solo funcionaría con el FFmpeg del PATH."
}

# Acepta rutas con '/' y guarda siempre barras invertidas (registro y accesos).
$InstallDir = $InstallDir -replace '/', '\'

Write-Host "Instalando $AppName $Version"
Write-Host "  Origen : $Source"
Write-Host "  Destino: $InstallDir"

# --- 2) Cerrar la app si está en marcha y copiar --------------------------
Get-Process -Name 'neko-screen-recorder' -ErrorAction SilentlyContinue |
    ForEach-Object { $_.Kill(); $_.WaitForExit(5000) }
Start-Sleep -Milliseconds 300

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null

foreach ($file in @($ExeName) + $Tools) {
    $from = Join-Path $Source $file
    $to = Join-Path $InstallDir $file
    Write-Host "  Copiando $file..."
    Copy-Item $from $to -Force
}

# El desinstalador viaja con la instalación para poder quitarla desde el menú
# de Windows o desde Agregar o quitar programas.
foreach ($file in @('Desinstalar.ps1', 'Desinstalar.cmd')) {
    $from = Join-Path $PSScriptRoot $file
    if (Test-Path $from) { Copy-Item $from (Join-Path $InstallDir $file) -Force }
}

$exePath = Join-Path $InstallDir $ExeName

# --- 3) Acceso directo en el menú Inicio ----------------------------------
if (-not $NoShortcut) {
    $startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
    $link = Join-Path $startMenu "$AppName.lnk"
    $shell = New-Object -ComObject WScript.Shell
    $sc = $shell.CreateShortcut($link)
    $sc.TargetPath = $exePath
    $sc.WorkingDirectory = $InstallDir
    $sc.IconLocation = "$exePath,0"
    $sc.Description = 'Grabador de pantalla con NVENC'
    $sc.Save()
    Write-Host "  Acceso directo: $link"
}

# --- 4) Entrada en "Agregar o quitar programas" ---------------------------
if (-not $NoRegistry) {
    $key = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\NekoScreenRecorder"
    New-Item -Path $key -Force | Out-Null
    $sizeKb = [int]((Get-ChildItem $InstallDir -File |
        Measure-Object -Property Length -Sum).Sum / 1KB)

    $props = @{
        DisplayName     = $AppName
        DisplayVersion  = $Version
        Publisher       = 'Neko'
        DisplayIcon     = "$exePath,0"
        InstallLocation = $InstallDir
        UninstallString = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$InstallDir\Desinstalar.ps1`""
        QuietUninstallString = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$InstallDir\Desinstalar.ps1`" -Quiet"
        NoModify        = 1
        NoRepair        = 1
        EstimatedSize   = $sizeKb
    }
    foreach ($name in $props.Keys) {
        $type = 'String'
        if ($props[$name] -is [int]) { $type = 'DWord' }
        New-ItemProperty -Path $key -Name $name -Value $props[$name] -PropertyType $type -Force | Out-Null
    }
}

Write-Host ''
Write-Host "Listo. Ejecuta '$AppName' desde el menú Inicio." -ForegroundColor Green
