# Draws assets/app.ico (a blue magnifying glass, same as the tray icon) at several sizes.
Add-Type -AssemblyName System.Drawing
$sizes = 16, 20, 24, 32, 40, 48, 64, 256
$pngs = foreach ($size in $sizes) {
    $bmp = New-Object System.Drawing.Bitmap $size, $size
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $s = $size / 32.0
    $blue = [System.Drawing.Color]::FromArgb(37, 99, 235)
    $lens = New-Object System.Drawing.Pen $blue, ([float](3.6 * $s))
    $handle = New-Object System.Drawing.Pen $blue, ([float](5.2 * $s))
    $handle.StartCap = 'Round'; $handle.EndCap = 'Round'
    $fill = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(70, 147, 197, 253))
    $rect = New-Object System.Drawing.RectangleF ([float](3.5 * $s)), ([float](3.5 * $s)), ([float](18 * $s)), ([float](18 * $s))
    $g.FillEllipse($fill, $rect); $g.DrawEllipse($lens, $rect)
    $g.DrawLine($handle, [float](20 * $s), [float](20 * $s), [float](28 * $s), [float](28 * $s))
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
    , $ms.ToArray()
}
$out = Join-Path $PSScriptRoot '..\assets\app.ico'
$fs = [System.IO.File]::Create($out)
$w = New-Object System.IO.BinaryWriter $fs
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $sz = $sizes[$i]; $d = if ($sz -ge 256) { 0 } else { $sz }
    $w.Write([byte]$d); $w.Write([byte]$d); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$pngs[$i].Length); $w.Write([uint32]$offset)
    $offset += $pngs[$i].Length
}
foreach ($p in $pngs) { $w.Write($p) }
$w.Close()
Write-Output "Wrote $out"
