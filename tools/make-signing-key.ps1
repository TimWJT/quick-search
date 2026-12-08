# Makes the key that releases are signed with. The app only installs an update whose signature
# matches the public half, built in from assets/update-key.pub, so someone who gets into the
# GitHub releases still can't push an installer to everyone.
#
#   powershell -File tools\make-signing-key.ps1
#
# Then give the private half to the release workflow, and keep the file somewhere safe:
#
#   Get-Content $HOME\quick-search-update-signing-key.txt -Raw | gh secret set UPDATE_SIGNING_KEY -R TimWJT/quick-search
#
# Only run this once. Copies already installed only trust the key they were built with, so a new
# key means none of them can update until they're reinstalled by hand.

param(
    [string]$Out = "$HOME\quick-search-update-signing-key.txt",
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$OutPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
$pub = Join-Path $PSScriptRoot '..\assets\update-key.pub'
if (((Test-Path $pub) -or (Test-Path $OutPath)) -and -not $Force) {
    throw "A signing key already exists ($pub or $OutPath). Replacing it stops installed copies from updating; use -Force if you really mean to."
}

$ec = [System.Security.Cryptography.ECDsa]::Create([System.Security.Cryptography.ECCurve+NamedCurves]::nistP256)
$p = $ec.ExportParameters($true)
$hex = -join (($p.Q.X + $p.Q.Y) | ForEach-Object { $_.ToString('x2') })

# Private: D, X and Y, base64. Public: X and Y, hex.
[IO.File]::WriteAllText($OutPath, [Convert]::ToBase64String($p.D + $p.Q.X + $p.Q.Y))
[IO.File]::WriteAllText((Resolve-Path (Split-Path $pub)).Path + '\update-key.pub', "$hex`n")

Write-Host "Public key written to assets\update-key.pub (commit it)."
Write-Host "Private key written to $OutPath. Back it up somewhere safe, then run:"
Write-Host "  Get-Content `"$OutPath`" -Raw | gh secret set UPDATE_SIGNING_KEY -R TimWJT/quick-search"
