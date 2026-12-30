#Requires -Version 7
<#
.SYNOPSIS
Builds the Microsoft Store package from a release build of Perchbar.

.DESCRIPTION
The version comes from app/tauri.conf.json, the name and publisher from
identity.json. Nothing is signed: the Store does that. Needs the Windows SDK.

.EXAMPLE
packaging/store/build.ps1 -Exe target/release/perchbar.exe -Arch arm64 -Out target/store
Writes target/store/Perchbar-<version>-arm64.msix.

.EXAMPLE
packaging/store/build.ps1 -Exe target/release/perchbar.exe -Arch arm64 -Out target/store -LayoutOnly
Writes the unpacked folder target/store/Perchbar-<version>-arm64, for a test in developer mode.

.EXAMPLE
packaging/store/build.ps1 -Bundle target/store -Out target/store
Puts the x64 and the arm64 package together in target/store/Perchbar-<version>.msixbundle.
#>
[CmdletBinding(DefaultParameterSetName = "Package")]
param(
  [Parameter(Mandatory, ParameterSetName = "Package")][string]$Exe,
  [Parameter(Mandatory, ParameterSetName = "Package")][ValidateSet("x64", "arm64")][string]$Arch,
  [Parameter(ParameterSetName = "Package")][switch]$LayoutOnly,
  [Parameter(Mandatory, ParameterSetName = "Bundle")][string]$Bundle,
  [Parameter(Mandatory)][string]$Out
)
$ErrorActionPreference = "Stop"

# The newest Windows SDK that has the tool for this PC.
function Find-SdkTool([string]$Name) {
  $os = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToLower()
  $tool = Get-ChildItem "${env:ProgramFiles(x86)}/Windows Kits/10/bin/10.*/$os/$Name" -ErrorAction Ignore |
    Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
  if (-not $tool) { throw "$Name is not on this PC. Install the Windows SDK." }
  $tool.FullName
}

function Invoke-SdkTool([string]$Name, [string[]]$Arguments) {
  $output = & (Find-SdkTool $Name) @Arguments 2>&1
  if ($LASTEXITCODE -ne 0) {
    $output | Out-Host
    throw "$Name $($Arguments[0]) failed with exit code $LASTEXITCODE"
  }
  $output | Where-Object { "$_".Trim() } | Select-Object -Last 1 | Out-Host
}

# The processor an exe is built for, from its PE header.
function Get-ExeArch([string]$Path) {
  $bytes = [IO.File]::ReadAllBytes($Path)
  $pe = if ($bytes.Length -ge 64) { [BitConverter]::ToInt32($bytes, 0x3C) } else { -1 }
  if ($pe -lt 0 -or $pe + 6 -gt $bytes.Length -or [BitConverter]::ToUInt32($bytes, $pe) -ne 0x4550) {
    throw "$Path is not a Windows program"
  }
  $machine = [BitConverter]::ToUInt16($bytes, $pe + 4)
  switch ($machine) {
    0x8664 { "x64" }
    0xAA64 { "arm64" }
    default { "0x{0:X4}" -f $machine }
  }
}

$version = (Get-Content "$PSScriptRoot/../../app/tauri.conf.json" -Raw | ConvertFrom-Json).version
if ($version -notmatch '^\d+\.\d+\.\d+$') {
  throw "The Store needs a version like 1.2.3, but tauri.conf.json says $version"
}
$outDir = (New-Item -ItemType Directory -Force $Out).FullName
$work = (New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) "perchbar-store-$(New-Guid)")).FullName

try {
  if ($Bundle) {
    $names = "x64", "arm64" | ForEach-Object { "Perchbar-$version-$_.msix" }
    foreach ($name in $names) {
      $file = Join-Path $Bundle $name
      if (-not (Test-Path $file)) { throw "$name is not in $Bundle" }
      Copy-Item $file $work
    }
    $target = Join-Path $outDir "Perchbar-$version.msixbundle"
    Invoke-SdkTool makeappx.exe @("bundle", "/d", $work, "/p", $target, "/bv", "$version.0", "/o")
    Write-Host "Wrote $target"
    return
  }

  $exePath = (Resolve-Path $Exe).Path
  $exeArch = Get-ExeArch $exePath
  if ($exeArch -ne $Arch) { throw "$Exe is built for $exeArch, not for $Arch" }

  $target = Join-Path $outDir "Perchbar-$version-$Arch"
  if ($LayoutOnly -and (Test-Path $target)) { throw "$target already exists. Remove it first." }

  $identity = Get-Content "$PSScriptRoot/identity.json" -Raw | ConvertFrom-Json
  $values = @{
    NAME           = $identity.name
    PUBLISHER      = $identity.publisher
    PUBLISHER_NAME = $identity.publisherDisplayName
    VERSION        = "$version.0"
    ARCH           = $Arch
  }
  $manifest = Get-Content "$PSScriptRoot/AppxManifest.xml" -Raw
  $manifest = $manifest -replace '(?s)<!-- Template:.*?-->\r?\n', ''
  foreach ($key in $values.Keys) {
    if (-not $values[$key]) { throw "identity.json has no value for $key" }
    $manifest = $manifest.Replace("{{$key}}", [Security.SecurityElement]::Escape($values[$key]))
  }
  if ($manifest.Contains("{{")) { throw "AppxManifest.xml has a placeholder that build.ps1 does not know" }

  $layout = (New-Item -ItemType Directory "$work/layout").FullName
  Set-Content "$layout/AppxManifest.xml" $manifest -NoNewline
  Copy-Item "$PSScriptRoot/Assets" $layout -Recurse

  # resources.pri lists the images per size and theme. Without it Windows puts
  # a plate behind the icon on the taskbar.
  $config = "$work/priconfig.xml"
  Invoke-SdkTool makepri.exe @("createconfig", "/cf", $config, "/dq", "en-us", "/pv", "10.0.0", "/o")
  # One file for all sizes, instead of one per resource package.
  $xml = [xml](Get-Content $config -Raw)
  $xml.resources.RemoveChild($xml.resources.SelectSingleNode("packaging")) | Out-Null
  $xml.Save($config)
  Invoke-SdkTool makepri.exe @("new", "/pr", $layout, "/cf", $config, "/mn", "$layout/AppxManifest.xml",
    "/of", "$layout/resources.pri", "/o")

  Copy-Item $exePath "$layout/perchbar.exe"

  if ($LayoutOnly) {
    Copy-Item $layout $target -Recurse
    Write-Host "Wrote $target"
  } else {
    Invoke-SdkTool makeappx.exe @("pack", "/d", $layout, "/p", "$target.msix", "/h", "SHA256", "/o")
    Write-Host "Wrote $target.msix"
  }
} finally {
  Remove-Item $work -Recurse -Force
}
