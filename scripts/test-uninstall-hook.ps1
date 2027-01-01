# Tests the uninstall hook in app/installer/hooks.nsh: builds a small
# uninstaller around it and runs that on temporary folders. Perchbar and its
# data are never touched.
#
#   pwsh scripts/test-uninstall-hook.ps1 [-MakeNsis <makensis.exe>]
param(
    [string]$MakeNsis = "${env:ProgramFiles(x86)}\NSIS\makensis.exe",
    [string]$Hooks
)
$ErrorActionPreference = "Stop"

# The hook file that `tauri build` uses.
$app = Join-Path $PSScriptRoot "../app"
$conf = Get-Content "$app/tauri.conf.json" -Raw | ConvertFrom-Json
if (-not $Hooks) { $Hooks = Join-Path $app $conf.bundle.windows.nsis.installerHooks }
$Hooks = (Resolve-Path $Hooks).Path
# Only the define, which the test replaces, may name a real folder. Otherwise
# this test would delete the data of whoever runs it.
# This line of the update hook only asks who uses a file.
$asks = 'System::Call ''rstrtmgr::RmRegisterResources(i r1, i 1, *w s, i 0, p 0, i 0, p 0)'' "$INSTDIR\${MAINBINARYNAME}.exe"'
# This line of the install hook only writes a value in the registry.
$registers = 'WriteRegStr SHCTX "${UNINSTKEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"'
$paths = @(Get-Content $Hooks | Where-Object { $_ -notmatch '^\s*;' -and $_.Trim() -notin $asks, $registers -and $_ -match '\$(LOCAL)?APPDATA\b(?! != "")|\$PROFILE|\$INSTDIR' })
if ($paths.Count -ne 1 -or $paths[0].Trim() -ne '!define PERCHBAR_DATA "$APPDATA\Perchbar"') {
    throw "Not run: the hook must name the data folder once, in PERCHBAR_DATA"
}

# A space in the path, as in many user names.
$root = Join-Path ([IO.Path]::GetTempPath()) "perchbar hook $([guid]::NewGuid().ToString('N'))"
$data = "$root\Perchbar"
$outside = "$root\outside"
$app = "$root\app"
# Stands in for the entry of Perchbar in Installed apps.
$key = "Software\$(Split-Path $root -Leaf)"
New-Item -ItemType Directory $app | Out-Null

# Reads its options the way Tauri's installer.nsi does.
$script = @"
Unicode true
RequestExecutionLevel user
!include FileFunc.nsh
Var UpdateMode
Var DeleteAppDataCheckboxState
!define PERCHBAR_DATA "$data"
!define UNINSTKEY "$key"
!include "$Hooks"
Name "Perchbar hook test"
OutFile "$root\make.exe"
InstallDir "$app"
Section
  WriteUninstaller "$app\uninstall.exe"
  !ifmacrodef NSIS_HOOK_POSTINSTALL
    !insertmacro NSIS_HOOK_POSTINSTALL
  !endif
SectionEnd
Function un.onInit
  `${un.GetParameters} `$R0
  `${GetOptions} `$R0 "/UPDATE" `$UpdateMode
  `${IfNot} `${Errors}
    StrCpy `$UpdateMode 1
  `${EndIf}
  `${GetOptions} `$R0 "/DELETEAPPDATA" `$DeleteAppDataCheckboxState
  `${IfNot} `${Errors}
    StrCpy `$DeleteAppDataCheckboxState 1
  `${EndIf}
FunctionEnd
Section Uninstall
  !insertmacro NSIS_HOOK_POSTUNINSTALL
SectionEnd
"@

$failed = 0
function Check([string]$What, [bool]$Ok) {
    if ($Ok) { "ok    $What" } else { "FAIL  $What"; $script:failed++ }
}

function Uninstall([string]$Options) {
    # `_?=` keeps the uninstaller in place, so that waiting for it works.
    $p = Start-Process "$app\uninstall.exe" "/S $Options _?=$app" -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "The uninstaller ended with $($p.ExitCode)" }
}

function New-Data {
    New-Item -ItemType Directory -Force "$data\widgets\clock\deep", "$data\secrets", "$root\Perchbar-other", $outside | Out-Null
    foreach ($f in "app.json", "instances.json.bak-1", "widgets\clock\deep\a.js", "secrets\x.bin") {
        Set-Content "$data\$f" "x"
    }
    Set-Content "$root\Perchbar-other\keep.txt", "$outside\keep.txt" "x"
    (Get-Item "$data\app.json").Attributes = "ReadOnly, Hidden"
}

try {
    [IO.File]::WriteAllText("$root\test.nsi", $script)
    & $MakeNsis /V2 "$root\test.nsi"
    if ($LASTEXITCODE -ne 0) { throw "makensis failed" }
    Start-Process "$root\make.exe" "/S" -Wait

    $quiet = (Get-ItemProperty "HKCU:\$key" -ErrorAction Ignore).QuietUninstallString
    Check "programs such as winget can find the silent uninstall" ($quiet -eq "`"$app\uninstall.exe`" /S")

    New-Data
    New-Item -ItemType Junction "$data\widgets\mine" -Target $outside | Out-Null
    $before = (Get-ChildItem $data -Recurse -Force).Count

    Uninstall ""
    Check "a silent uninstall keeps everything" ((Get-ChildItem $data -Recurse -Force).Count -eq $before)
    Uninstall "/UPDATE"
    Check "an update keeps everything" ((Get-ChildItem $data -Recurse -Force).Count -eq $before)
    Uninstall "/UPDATE /DELETEAPPDATA"
    Check "an update keeps everything, also with the box ticked" ((Get-ChildItem $data -Recurse -Force).Count -eq $before)

    Uninstall "/DELETEAPPDATA"
    Check "the ticked box deletes the data" (-not (Test-Path $data))
    Check "a linked folder keeps its files" (Test-Path "$outside\keep.txt")
    Check "a folder with a similar name stays" (Test-Path "$root\Perchbar-other\keep.txt")

    Uninstall "/DELETEAPPDATA"
    Check "no data folder is fine" (-not (Test-Path $data))

    New-Item -ItemType Junction $data -Target $outside | Out-Null
    Uninstall "/DELETEAPPDATA"
    Check "a data folder that is a link goes" (-not (Test-Path $data))
    Check "what it links to stays" (Test-Path "$outside\keep.txt")
}
finally {
    Remove-Item "HKCU:\$key" -Recurse -ErrorAction Ignore
    # Does not follow links, and everything they point to is in here anyway.
    # A virus scanner can hold an exe for a moment after it ran.
    foreach ($try in 1..20) {
        Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
        if (-not (Test-Path $root)) { break }
        Start-Sleep -Milliseconds 250
    }
}
if ($failed) { throw "$failed checks failed" }