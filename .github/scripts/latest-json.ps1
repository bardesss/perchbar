# Writes latest.json, which lists the installers of a release with their signatures.
# The app shows the changelog in it before an update.

param([string]$Version, [string]$Repo, [string]$Dist, [string]$Changelog, [string]$Out)

$ErrorActionPreference = "Stop"

if (-not (Test-Path $Changelog -PathType Leaf)) { throw "Missing $Changelog" }

function Get-Platform([string]$Arch) {
    $setup = "Perchbar-$Version-$Arch-setup.exe"
    if (-not (Test-Path "$Dist/$setup" -PathType Leaf)) { throw "Missing $setup" }
    $sig = "$Dist/$setup.sig"
    $signature = if (Test-Path $sig -PathType Leaf) { "$(Get-Content $sig -Raw)".Trim() }
    if (-not $signature) { throw "Missing $setup.sig" }
    [ordered]@{
        signature = $signature
        url       = "https://github.com/$Repo/releases/download/v$Version/$setup"
    }
}

[ordered]@{
    version   = $Version
    pub_date  = [DateTime]::UtcNow.ToString("yyyy-MM-ddTHH:mm:ssZ", [cultureinfo]::InvariantCulture)
    # Not Get-Content: ConvertTo-Json can write its text as an object.
    notes     = [IO.File]::ReadAllText((Resolve-Path $Changelog))
    platforms = [ordered]@{
        "windows-x86_64"  = Get-Platform "x64"
        "windows-aarch64" = Get-Platform "arm64"
    }
} | ConvertTo-Json | Set-Content $Out -Encoding utf8NoBOM
