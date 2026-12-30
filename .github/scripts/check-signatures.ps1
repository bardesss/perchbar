# Checks that both installers of a release are signed with the key that is built
# into the app, for this version. The Tauri CLI does not compare the two keys, and
# installed copies would reject the release.

param([string]$Version, [string]$Dist, [string]$Config)

$ErrorActionPreference = "Stop"

# Public keys and .sig files are minisign text in base64. Line 2 is base64 again:
# 2 bytes for the algorithm, 8 for the key id, then the key or signature.
function Get-Lines([string]$Base64) {
    [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Base64.Trim())) -split "\r?\n"
}
function Get-KeyId([string[]]$Lines) {
    [Convert]::ToHexString([Convert]::FromBase64String($Lines[1])[2..9])
}

$pubkey = (Get-Content $Config -Raw | ConvertFrom-Json).plugins.updater.pubkey
try { $expectedId = Get-KeyId (Get-Lines $pubkey) } catch { throw "Cannot read plugins.updater.pubkey in ${Config}: $_" }

$expected = "x64", "arm64" | ForEach-Object { "Perchbar-$Version-$_-setup.exe" }
$found = @(Get-ChildItem "$Dist/*.exe").Name
foreach ($name in $expected) { if ($name -notin $found) { throw "Missing $name" } }
foreach ($name in $found) { if ($name -notin $expected) { throw "Unexpected installer $name" } }

foreach ($name in $expected) {
    $sig = "$Dist/$name.sig"
    if (-not (Test-Path $sig -PathType Leaf)) { throw "Missing $name.sig" }
    try {
        $lines = Get-Lines (Get-Content $sig -Raw)
        $id = Get-KeyId $lines
    } catch { throw "$name.sig is not a signature: $_" }
    if ($id -ne $expectedId) {
        throw "$name.sig was made with key $id, but plugins.updater.pubkey is key $expectedId"
    }
    # The trusted comment is a list of fields with tabs between them.
    $versions = @($lines[2] -replace "^trusted comment: ", "" -split "\t" | Where-Object { $_ -like "version:*" })
    if ($versions.Count -ne 1 -or $versions[0] -cne "version:$Version") {
        $signedFor = if ($versions) { $versions -join ", " } else { "no version" }
        throw "$name.sig is signed for $signedFor, expected version:$Version"
    }
    "$name is signed with key $id for version $Version"
}
