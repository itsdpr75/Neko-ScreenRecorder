# Crea la carpeta portable dist\NekoScreenRecorder (ejecutable + FFmpeg) y,
# opcionalmente, el ZIP y el instalador Setup.exe (Inno Setup).
#
# Uso:  .\setup\Crear-Paquete.ps1 [-Build] [-Zip] [-Setup]

param(
    [switch]$Build,
    [switch]$Zip,
    [switch]$Setup
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$release = Join-Path $root 'target\release'
$exeName = 'neko-screen-recorder.exe'
$version = '1.4.0'

if ($Build) {
    Write-Host 'Compilando (cargo build --release)...'
    Push-Location $root
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build falló con código $LASTEXITCODE" }
    }
    finally { Pop-Location }
}

$exe = Join-Path $release $exeName
if (-not (Test-Path $exe)) {
    throw "No existe $exe. Ejecuta con -Build para compilar primero."
}
foreach ($tool in 'ffmpeg.exe', 'ffprobe.exe') {
    if (-not (Test-Path (Join-Path $release $tool))) {
        throw "Falta $tool en $release. build.rs lo copia al compilar; si no lo encuentra, define NEKO_FFMPEG_DIR."
    }
}

$dist = Join-Path $root 'dist\NekoScreenRecorder'
if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
New-Item -ItemType Directory -Path $dist -Force | Out-Null

$files = @(
    @{ From = $exe;                                     To = $exeName },
    @{ From = Join-Path $release 'ffmpeg.exe';           To = 'ffmpeg.exe' },
    @{ From = Join-Path $release 'ffprobe.exe';          To = 'ffprobe.exe' },
    @{ From = Join-Path $root 'README.md';               To = 'README.md' },
    @{ From = Join-Path $root 'LICENSE';                 To = 'LICENSE.txt' },
    @{ From = Join-Path $root 'ui\assets\OFL-NekoSansCJK.txt'; To = 'FUENTE-LICENCIA.txt' },
    @{ From = Join-Path $PSScriptRoot 'Instalar.ps1';    To = 'Instalar.ps1' },
    @{ From = Join-Path $PSScriptRoot 'Desinstalar.ps1'; To = 'Desinstalar.ps1' },
    @{ From = Join-Path $PSScriptRoot 'Instalar.cmd';    To = 'Instalar.cmd' },
    @{ From = Join-Path $PSScriptRoot 'Desinstalar.cmd'; To = 'Desinstalar.cmd' }
)
foreach ($file in $files) {
    if (-not (Test-Path $file.From)) { throw "Falta $($file.From)" }
    Copy-Item $file.From (Join-Path $dist $file.To) -Force
}

# FFmpeg se distribuye bajo GPL v3 (build "full" de gyan.dev): hay que llevar
# la nota de licencia junto a los binarios.
$license = @'
Este paquete incluye ffmpeg.exe y ffprobe.exe del build "full" de gyan.dev
(https://www.gyan.dev/ffmpeg/builds/), compilado con --enable-gpl, por lo que
se distribuye bajo la GNU General Public License v3.

Licencia: https://ffmpeg.org/legal.html
Código fuente de FFmpeg: https://ffmpeg.org/download.html
Configuración exacta del build: ffmpeg -version

Neko ScreenRecorder no modifica FFmpeg: solo lo ejecuta como proceso aparte, por
lo que su licencia (AGPL v3, ver LICENSE.txt) no se extiende a los binarios de
FFmpeg ni al revés.
'@
Set-Content -Path (Join-Path $dist 'FFmpeg-LICENCIA.txt') -Value $license -Encoding UTF8

Write-Host "Carpeta portable lista: $dist"

if ($Zip) {
    $zipPath = Join-Path $root "dist\NekoScreenRecorder-$version.zip"
    if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
    Write-Host "Comprimiendo en $zipPath (puede tardar un par de minutos)..."
    Compress-Archive -Path (Join-Path $dist '*') -DestinationPath $zipPath -CompressionLevel Optimal
    Write-Host "ZIP listo: $zipPath"
}

if ($Setup) {
    $iscc = @(
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
        (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe')
    ) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if (-not $iscc) {
        throw "No se encontró Inno Setup (ISCC.exe). Instálalo con: winget install --id JRSoftware.InnoSetup"
    }
    Write-Host "Compilando el instalador con $iscc"
    & $iscc (Join-Path $PSScriptRoot 'neko-setup.iss')
    if ($LASTEXITCODE -ne 0) { throw "ISCC falló con código $LASTEXITCODE" }
    Write-Host "Setup listo: $(Join-Path $root "dist\NekoScreenRecorder-$version-Setup.exe")"
}
