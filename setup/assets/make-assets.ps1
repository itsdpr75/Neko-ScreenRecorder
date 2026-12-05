Add-Type -AssemblyName System.Drawing
$here = $PSScriptRoot
$emblemPath = Join-Path $here 'emblem.jpg'
$emblem = [System.Drawing.Image]::FromFile($emblemPath)

# Fondo del emblema (esquina): así el recorte se funde con el fondo del asistente.
$probe = New-Object System.Drawing.Bitmap($emblemPath)
$bg = $probe.GetPixel(6, 6)
$probe.Dispose()

function New-LargeImage([string]$path, [int]$w, [int]$h) {
    $bmp = New-Object System.Drawing.Bitmap($w, $h)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear($bg)
    $g.InterpolationMode = 'HighQualityBicubic'
    $g.PixelOffsetMode = 'HighQuality'
    $g.DrawImage($emblem, 0, [int](($h - $w) / 2), $w, $w)
    # Oscurece todo por igual (emblema y fondo) para acercarlo al gris del tema oscuro.
    $shade = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(115, 0, 0, 0))
    $g.FillRectangle($shade, 0, 0, $w, $h)
    $shade.Dispose()
    $g.Dispose()
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

function New-SmallImage([string]$path, [int]$size) {
    $bmp = New-Object System.Drawing.Bitmap($size, $size)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.InterpolationMode = 'HighQualityBicubic'
    $g.DrawImage($emblem, 0, 0, $size, $size)
    $shade = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(115, 0, 0, 0))
    $g.FillRectangle($shade, 0, 0, $size, $size)
    $shade.Dispose()
    $g.Dispose()
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

New-LargeImage (Join-Path $here 'wizard-dark.png') 164 314
New-SmallImage (Join-Path $here 'wizard-small.png') 55

# Icono .ico multi-tamaño (PNG comprimido, formato Vista+).
$sizes = 16, 24, 32, 48, 64, 128, 256
$frames = @()
foreach ($s in $sizes) {
    $tmp = Join-Path $env:TEMP ("neko-ico-$s.png")
    New-SmallImage $tmp $s
    $frames += , @{ Size = $s; Bytes = [System.IO.File]::ReadAllBytes($tmp) }
    Remove-Item $tmp -Force
}

$ico = Join-Path $here 'neko.ico'
$fs = [System.IO.File]::Create($ico)
$bw = New-Object System.IO.BinaryWriter($fs)
$bw.Write([uint16]0)
$bw.Write([uint16]1)
$bw.Write([uint16]$frames.Count)
$offset = 6 + 16 * $frames.Count
foreach ($frame in $frames) {
    $dim = if ($frame.Size -ge 256) { 0 } else { $frame.Size }
    $bw.Write([byte]$dim)
    $bw.Write([byte]$dim)
    $bw.Write([byte]0)
    $bw.Write([byte]0)
    $bw.Write([uint16]1)
    $bw.Write([uint16]32)
    $bw.Write([uint32]$frame.Bytes.Length)
    $bw.Write([uint32]$offset)
    $offset += $frame.Bytes.Length
}
foreach ($frame in $frames) { $bw.Write($frame.Bytes) }
$bw.Flush()
$bw.Dispose()

Write-Host "Fondo muestreado: R=$($bg.R) G=$($bg.G) B=$($bg.B)"
Get-ChildItem $here -File | Select-Object Name, Length | Format-Table -AutoSize
