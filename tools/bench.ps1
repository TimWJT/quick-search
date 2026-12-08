<#
.SYNOPSIS
Times qs against Everything's es.exe on the same queries, end to end (process start, query and
output), and compares their match counts and RAM.

.DESCRIPTION
Runs each query in bench-queries.txt -Warmup times untimed, then -Runs times timed, for each tool.
Prints min, p50 and p95 in ms, and saves a CSV to bench-results\.
A tool that's missing or not built yet (qs exits 3) is shown as n/a and skipped.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\bench.ps1
.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\bench.ps1 -Runs 50 -Max 1000 -EsPath C:\Tools\es.exe
#>
param(
    [string]$EsPath,
    [string]$QfPath = (Join-Path $PSScriptRoot '..\target\release\qs.exe'),
    [string]$QueryFile = (Join-Path $PSScriptRoot 'bench-queries.txt'),
    [int]$Runs = 20,
    [int]$Warmup = 2,
    [int]$Max = 100
)
$ErrorActionPreference = 'Stop'

function Find-Es {
    if ($EsPath) { if (Test-Path $EsPath) { return (Resolve-Path $EsPath).Path } else { throw "es.exe not found at $EsPath" } }
    $cmd = Get-Command es.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    foreach ($dir in @("$env:ProgramFiles\Everything", "${env:ProgramFiles(x86)}\Everything", "$env:LOCALAPPDATA\Programs\Everything")) {
        $p = Join-Path $dir 'es.exe'
        if (Test-Path $p) { return $p }
    }
    return $null
}

# Quote one argument by the Windows command-line rules (backslashes only matter before a quote).
function ConvertTo-Arg([string]$a) {
    if ($a -ne '' -and $a -notmatch '[\s"]') { return $a }
    $out = '"'; $bs = 0
    foreach ($c in $a.ToCharArray()) {
        if ($c -eq '\') { $bs++; continue }
        if ($c -eq '"') { $out += ('\' * (2 * $bs + 1)) + '"' } else { $out += ('\' * $bs) + $c }
        $bs = 0
    }
    return $out + ('\' * (2 * $bs)) + '"'
}

# Runs a tool once. Returns elapsed ms, exit code and output lines.
function Invoke-Timed([string]$exe, [string[]]$argv) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $exe
    $psi.Arguments = ($argv | ForEach-Object { ConvertTo-Arg $_ }) -join ' '
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $p = [System.Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEnd()
    $p.WaitForExit()
    $sw.Stop()
    [pscustomobject]@{ Ms = $sw.Elapsed.TotalMilliseconds; Exit = $p.ExitCode; Out = $out }
}

function Get-Percentile([double[]]$sorted, [double]$pct) {
    $i = [math]::Ceiling($pct / 100 * $sorted.Count) - 1
    return $sorted[[math]::Max(0, [math]::Min($i, $sorted.Count - 1))]
}

# Per-tool argument builders: (tokens, max) -> args, and (tokens) -> args that print the count.
$tools = [ordered]@{}
$es = Find-Es
if ($es) {
    $tools['es'] = @{ Exe = $es; List = { param($t, $m) @($t) + @('-n', "$m") }; Count = { param($t) @($t) + @('-get-result-count') } }
} else {
    Write-Warning "es.exe not found. It's Everything's separate command-line tool (voidtools.com > Downloads > ES). Put it next to Everything.exe or pass -EsPath."
}
$qs = if (Test-Path $QfPath) { (Resolve-Path $QfPath).Path } else { $null }
if ($qs) {
    $probe = Invoke-Timed $qs @('--status')
    if ($probe.Exit -eq 3) { Write-Warning "qs can't search yet (exit 3); skipping it."; $qs = $null }
} else {
    Write-Warning "qs not found at $QfPath. Build it with: cargo build --release"
}
# Startup targets (CONSENSUS-v2): `qs --version` (process start only) no slower than `es.exe -version`,
# and `qs --status` (one pipe round trip) at most 2 ms above `qs --version`.
function Measure-Start([string]$exe, [string[]]$argv) {
    for ($i = 0; $i -lt [math]::Max($Warmup, 2); $i++) { [void](Invoke-Timed $exe $argv) }
    $t = [double[]](1..([math]::Max($Runs, 5)) | ForEach-Object { (Invoke-Timed $exe $argv).Ms } | Sort-Object)
    [pscustomobject]@{ Min = $t[0]; P50 = (Get-Percentile $t 50) }
}
$starts = [ordered]@{}
if ($es) { $starts['es.exe -version'] = Measure-Start $es @('-version') }
if (Test-Path $QfPath) { $starts['qs --version'] = Measure-Start (Resolve-Path $QfPath).Path @('--version') }
if ($qs) { $starts['qs --status'] = Measure-Start $qs @('--status') }
if ($starts.Count) {
    'Startup (ms):'
    foreach ($k in $starts.Keys) { '  {0,-18} min {1,7:N2}   p50 {2,7:N2}' -f $k, $starts[$k].Min, $starts[$k].P50 }
    if ($starts.Contains('es.exe -version') -and $starts.Contains('qs --version')) {
        $ok = $starts['qs --version'].P50 -le $starts['es.exe -version'].P50
        '  Target "qs starts no slower than es.exe": {0}' -f $(if ($ok) { 'PASS' } else { 'FAIL' })
    }
    if ($starts.Contains('qs --status')) {
        $gap = $starts['qs --status'].P50 - $starts['qs --version'].P50
        '  Target "pipe round trip <= 2 ms": {0:N2} ms, {1}' -f $gap, $(if ($gap -le 2) { 'PASS' } else { 'FAIL' })
    }
}
if ($qs) {
    $tools['qs'] =@{ Exe = $qs; List = { param($t, $m) @($t) + @('-n', "$m") }; Count = { param($t) @($t) + @('--count') } }
}
if ($tools.Count -eq 0) { throw 'Nothing to benchmark: neither es.exe nor a working qs was found.' }

$queries = Get-Content $QueryFile -Encoding UTF8 | Where-Object { $_.Trim() -and -not $_.TrimStart().StartsWith('#') }
$rows = New-Object System.Collections.Generic.List[object]

foreach ($q in $queries) {
    $tokens = @($q.Trim() -split '\s+')
    foreach ($name in $tools.Keys) {
        $t = $tools[$name]
        $listArgs = & $t.List $tokens $Max
        for ($i = 0; $i -lt $Warmup; $i++) { [void](Invoke-Timed $t.Exe $listArgs) }
        $times = @(); $exit = 0; $lines = 0
        for ($i = 0; $i -lt $Runs; $i++) {
            $r = Invoke-Timed $t.Exe $listArgs
            $times += $r.Ms; $exit = $r.Exit
            $lines = @($r.Out -split "`r?`n" | Where-Object { $_ }).Count
        }
        $countRun = Invoke-Timed $t.Exe (& $t.Count $tokens)
        $total = ($countRun.Out.Trim() -split "`r?`n")[-1]
        $sorted = [double[]]($times | Sort-Object)
        $rows.Add([pscustomobject]@{
            Query = $q; Tool = $name
            MinMs = [math]::Round($sorted[0], 2)
            P50Ms = [math]::Round((Get-Percentile $sorted 50), 2)
            P95Ms = [math]::Round((Get-Percentile $sorted 95), 2)
            Shown = $lines; Total = $total; Exit = $exit
        })
    }
}

$rows | Format-Table -AutoSize Query, Tool, MinMs, P50Ms, P95Ms, Shown, Total, Exit

# Totals that differ between tools are worth a look (different syntax handling or a missed file).
if ($tools.Count -gt 1) {
    $diff = $rows | Group-Object Query | Where-Object { @($_.Group.Total | Select-Object -Unique).Count -gt 1 }
    foreach ($g in $diff) { Write-Warning ("Totals differ for '{0}': {1}" -f $g.Name, (($g.Group | ForEach-Object { "$($_.Tool)=$($_.Total)" }) -join ', ')) }
}

'RAM (MB): working set / private bytes'
foreach ($pn in @('Everything', 'quicksearch-service')) {
    Get-Process $pn -ErrorAction SilentlyContinue | ForEach-Object {
        '  {0,-18} {1,8:N1} / {2,8:N1}' -f $pn, ($_.WorkingSet64 / 1MB), ($_.PrivateMemorySize64 / 1MB)
    }
}

$outDir = Join-Path $PSScriptRoot '..\bench-results'
New-Item -ItemType Directory -Force $outDir | Out-Null
$csv = Join-Path $outDir ("bench-{0:yyyyMMdd-HHmmss}.csv" -f (Get-Date))
$rows | Export-Csv -NoTypeInformation -Encoding UTF8 $csv
"Saved $((Resolve-Path $csv).Path)"
