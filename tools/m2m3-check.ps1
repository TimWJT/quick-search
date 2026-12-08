<#
.SYNOPSIS
Checks M2+M3 on the real drives. Run in an ADMIN PowerShell after `cargo build --release`.

.DESCRIPTION
1. qs --direct: full read and snapshot save, then two restarts from the snapshot (target under 500 ms).
2. qs --direct --live-test: creates, renames and deletes files in %TEMP% (target under 100 ms each).
3. qs --direct --bench: in-process query timings, same as M1.
With -Install it also installs the service, qs and the Quick Search window (copies them to
C:\Program Files\QuickSearch, starts the service), then
checks it from this window. The unelevated checks are in the output's last lines.

Everything is written to bench-results\m2m3-check.txt. Nothing is deleted except the test
snapshot it creates in bench-results\.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\m2m3-check.ps1
.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\m2m3-check.ps1 -Install
#>
param([switch]$Install)
$ErrorActionPreference = 'Continue'
$root = Split-Path $PSScriptRoot -Parent
$qs = Join-Path $root 'target\release\qs.exe'
$svc = Join-Path $root 'target\release\quicksearch-service.exe'
$ui = Join-Path $root 'target\release\quicksearch.exe'
$outDir = Join-Path $root 'bench-results'
New-Item -ItemType Directory -Force $outDir | Out-Null
$out = Join-Path $outDir 'm2m3-check.txt'
$snap = Join-Path $outDir 'm2m3-test.qfi'

$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { Write-Host 'Run this in an admin PowerShell (right-click PowerShell > Run as administrator).'; exit 3 }
foreach ($f in $qs, $svc, $ui) { if (-not (Test-Path $f)) { Write-Host "Missing $f. Run: cargo build --release"; exit 2 } }
Remove-Item $snap, "$snap.tmp" -ErrorAction SilentlyContinue

function Step($name, [scriptblock]$b) {
    Write-Host "== $name"
    "===== $name" | Out-File $out -Append -Encoding utf8
    $sw = [Diagnostics.Stopwatch]::StartNew()
    & $b 2>&1 | ForEach-Object { "$_" } | Tee-Object -Variable lines | Out-File $out -Append -Encoding utf8
    "----- exit $LASTEXITCODE, $($sw.ElapsedMilliseconds) ms wall" | Out-File $out -Append -Encoding utf8
}

"m2m3-check $(Get-Date -Format o)" | Out-File $out -Encoding utf8
Step 'cold: read every drive, save the snapshot' { & $qs --direct --status --snapshot $snap }
Step 'snapshot owner' { (Get-Acl $snap).Owner }
Step 'restart 1 from the snapshot' { & $qs --direct --status --snapshot $snap }
Step 'restart 2 from the snapshot' { & $qs --direct --status --snapshot $snap }
Step 'live test, 20 rounds' { & $qs --direct --live-test --runs 20 --snapshot $snap }
Step 'bench, in-process' { & $qs --direct --bench (Join-Path $root 'tools\bench-queries.txt') --snapshot $snap }

if ($Install) {
    Step 'install the service' { & $svc --install }
    Step 'service' { Get-Service QuickSearch | Format-List Name, Status, StartType | Out-String }
    # Wait for the first load (a full read the first time).
    $deadline = (Get-Date).AddSeconds(60)
    do { Start-Sleep -Milliseconds 500; $s = & "$env:ProgramFiles\QuickSearch\qs.exe" --status 2>&1 } while (($s -join ' ') -match 'indexing|still reading' -and (Get-Date) -lt $deadline)
    Step 'qs --status over the pipe' { & "$env:ProgramFiles\QuickSearch\qs.exe" --status }
    Step 'qs query over the pipe' { & "$env:ProgramFiles\QuickSearch\qs.exe" -n 5 --stats notepad.exe }
    Step 'snapshot folder ACL' {
        $a = Get-Acl "$env:ProgramData\QuickSearch"
        "Owner: $($a.Owner)"
        $a.Access | Format-Table IdentityReference, FileSystemRights, AccessControlType, IsInherited -AutoSize | Out-String
    }
    Step 'service log' { Get-Content "$env:ProgramData\QuickSearch\service.log" -Tail 20 }
}
Remove-Item $snap -ErrorAction SilentlyContinue
Write-Host "`nDone. Results: $out"
if ($Install) {
    Write-Host 'Now, in a NORMAL (not admin) PowerShell, run:  & "C:\Program Files\QuickSearch\qs.exe" --status'
    Write-Host 'Open the search window (not as admin):  & "C:\Program Files\QuickSearch\quicksearch.exe"'
}
