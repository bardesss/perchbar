# Tests the wait in app/installer/hooks.nsh: builds a small installer around it
# and runs that while a PowerShell uses a file in a temporary folder, the
# stand-in for perchbar.exe. Perchbar is never touched.
#
#   pwsh scripts/test-update-hook.ps1 [-MakeNsis <makensis.exe>]
param(
    [string]$MakeNsis = "${env:ProgramFiles(x86)}\NSIS\makensis.exe",
    [string]$Hooks
)
$ErrorActionPreference = "Stop"

# The hook file that `tauri build` uses.
if (-not $Hooks) {
    $app = Join-Path $PSScriptRoot "../app"
    $conf = Get-Content "$app/tauri.conf.json" -Raw | ConvertFrom-Json
    $Hooks = Join-Path $app $conf.bundle.windows.nsis.installerHooks
}
$Hooks = (Resolve-Path $Hooks).Path

# A space in the path, as in many user names.
$root = Join-Path ([IO.Path]::GetTempPath()) "perchbar hook $([guid]::NewGuid().ToString('N'))"
$app = "$root\app"
$exe = "$app\stand-in.exe"
New-Item -ItemType Directory $app | Out-Null

# Calls the hook where Tauri's installer.nsi does. Afterwards it asks Windows
# what Tauri's own check asks: is there a process that it may not close? With
# the answer 1, that check ends a silent installer.
function New-Installer([string]$Name, [string]$Defines, [string]$Hook = "NSIS_HOOK_PREINSTALL") {
    [IO.File]::WriteAllText("$root\$Name.nsi", @"
Unicode true
!pragma warning disable 6020 ; no uninstaller here, but the file has a function for it
RequestExecutionLevel user
!include LogicLib.nsh
!include FileFunc.nsh
$Defines
!include "$Hooks"
!define MAINBINARYNAME "stand-in"
Var UpdateMode
Var Started
Var Waited
Var Registers
Name "Perchbar hook test"
OutFile "$root\$Name.exe"
InstallDir "$app"
Function .onInit
  `${GetParameters} `$R0
  `${GetOptions} `$R0 "/UPDATE" `$UpdateMode
  `${IfNot} `${Errors}
    StrCpy `$UpdateMode 1
  `${EndIf}
FunctionEnd
Section
  StrCpy `$0 a
  StrCpy `$1 b
  StrCpy `$2 c
  StrCpy `$3 d
  StrCpy `$4 e
  Push bottom
  System::Call 'kernel32::GetTickCount() i .s'
  Pop `$Started
  !ifmacrodef $Hook
    !insertmacro $Hook
  !endif
  System::Call 'kernel32::GetTickCount() i .s'
  Pop `$Waited
  IntOp `$Waited `$Waited - `$Started
  Pop `$Registers
  StrCpy `$Registers "`$0`$1`$2`$3`$4`$Registers"

  System::Call 'rstrtmgr::RmStartSession(*i .r1, i 0, w .r2)'
  System::Call 'rstrtmgr::RmRegisterResources(i r1, i 1, *w s, i 0, p 0, i 0, p 0)' "`$INSTDIR\`${MAINBINARYNAME}.exe"
  System::Call 'rstrtmgr::RmGetList(i r1, *i .r2, *i 0, p 0, *i .r3) i .r0'
  System::Call 'rstrtmgr::RmEndSession(i r1)'
  `${If} `$0 = 234 ; ERROR_MORE_DATA, somebody uses it
    StrCpy `$0 "used"
  `${EndIf}
  IntOp `$3 `$3 & 1 ; RmRebootReasonPermissionDenied

  FileOpen `$R1 "$root\result.txt" w
  FileWrite `$R1 "`$Waited `$Registers `$0 `$3"
  FileClose `$R1
SectionEnd
"@)
    & $MakeNsis /V2 "$root\$Name.nsi"
    if ($LASTEXITCODE -ne 0) { throw "makensis failed" }
}

# On an ARM PC, the process that the installer may not close is a service of
# Windows. Here it is a PowerShell: this takes the right to end it away from
# everybody. The handle that started it keeps that right.
Add-Type -Namespace Hook -Name Win32 -MemberDefinition @"
[DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
public static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(string sddl, int revision, out IntPtr sd, IntPtr size);
[DllImport("advapi32.dll", SetLastError = true)]
public static extern bool SetKernelObjectSecurity(IntPtr handle, int information, IntPtr sd);
[DllImport("kernel32.dll")]
public static extern IntPtr LocalFree(IntPtr p);
"@
# An elevated PowerShell may end every process, and so may what it starts.
try { [Diagnostics.Process]::LeaveDebugMode() } catch { }

$user = $null
function Start-User([switch]$MayNotClose) {
    # Lets go of the file on the first line it gets, and lives on like the
    # service does.
    $code = "`$f = [IO.File]::Open('$exe', 'Open', 'Read', 'ReadWrite, Delete'); 'ready'; [Console]::ReadLine(); `$f.Close(); [Console]::ReadLine()"
    $info = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
    foreach ($a in "-NoProfile", "-Command", $code) { $info.ArgumentList.Add($a) }
    $info.UseShellExecute = $false
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $script:user = [Diagnostics.Process]::Start($info)
    if ($user.StandardOutput.ReadLine() -ne "ready") { throw "The file is not in use" }
    if ($MayNotClose) {
        $sd = [IntPtr]::Zero
        # SYNCHRONIZE and PROCESS_QUERY_LIMITED_INFORMATION for everybody
        $ok = [Hook.Win32]::ConvertStringSecurityDescriptorToSecurityDescriptorW("D:P(A;;0x101000;;;WD)", 1, [ref]$sd, 0) -and
            [Hook.Win32]::SetKernelObjectSecurity($user.Handle, 4, $sd) # DACL_SECURITY_INFORMATION
        if (-not $ok) { throw "Could not take the rights away" }
        [Hook.Win32]::LocalFree($sd) | Out-Null
    }
}
function Stop-User {
    if ($user) {
        $user.Kill()
        $user.WaitForExit()
        $script:user = $null
    }
}

$failed = 0
function Check([string]$What, [bool]$Ok) {
    if ($Ok) { "ok    $What" } else { "FAIL  $What ($($r.Text))"; $script:failed++ }
}

# Runs the installer. With $FreeAfter, the file is let go that many ms later.
function Install([string]$Name, [string]$Options, [int]$FreeAfter) {
    Remove-Item "$root\result.txt" -ErrorAction SilentlyContinue
    $p = Start-Process "$root\$Name.exe" "/S $Options" -PassThru
    if ($FreeAfter) {
        Start-Sleep -Milliseconds $FreeAfter
        $user.StandardInput.WriteLine()
    }
    if (-not $p.WaitForExit(60000)) {
        $p.Kill()
        throw "The installer hangs"
    }
    $text = Get-Content "$root\result.txt"
    $waited, $registers, $used, $denied = $text -split " "
    if ($registers -ne "abcdebottom") { throw "The hook changed a register or the stack: $text" }
    @{ Text = $text; Waited = [int]$waited; Used = $used -eq "used"; Denied = $denied -eq "1" }
}

try {
    New-Installer "real" ""
    # Ten looks take 2 seconds, so whoever waits without need takes that long.
    New-Installer "short" "!define PERCHBAR_WAIT_LOOKS 10`n!define PERCHBAR_WAIT_LOOKS_BY_HAND 10"
    # The hook of the uninstaller, which an installer with a window can run first.
    New-Installer "uninstall" "" "NSIS_HOOK_PREUNINSTALL"
    Set-Content $exe "x"

    Start-User -MayNotClose
    $r = Install "short" ""
    Check "an installer started by hand waits, but not forever" ($r.Denied -and $r.Waited -ge 2000 -and $r.Waited -lt 20000)
    $r = Install "short" "/UPDATE"
    Check "an update waits, but not forever" ($r.Denied -and $r.Waited -ge 2000 -and $r.Waited -lt 20000)
    $r = Install "real" "/UPDATE" 5000
    Check "an update goes on when the file is free" (-not $r.Used -and $r.Waited -ge 500 -and $r.Waited -lt 10000)
    Stop-User

    Start-User -MayNotClose
    $r = Install "real" "" 3000
    Check "an installer started by hand goes on when the file is free" (-not $r.Used -and $r.Waited -ge 500 -and $r.Waited -lt 10000)
    Stop-User

    Start-User -MayNotClose
    $r = Install "uninstall" "" 3000
    Check "the uninstaller goes on when the file is free" (-not $r.Used -and $r.Waited -ge 500 -and $r.Waited -lt 10000)
    Stop-User

    Start-User
    $r = Install "short" ""
    Check "by hand, no wait for a Perchbar that the installer can close" ($r.Used -and -not $r.Denied -and $r.Waited -lt 2000)
    $r = Install "short" "/UPDATE"
    Check "no wait for a Perchbar that the installer can close" ($r.Used -and -not $r.Denied -and $r.Waited -lt 2000)
    Stop-User

    $r = Install "short" "/UPDATE"
    Check "no wait when nobody uses the file" (-not $r.Used -and $r.Waited -lt 2000)
    $r = Install "short" ""
    Check "by hand, no wait when nobody uses the file" (-not $r.Used -and $r.Waited -lt 2000)

    $acl = Get-Acl $exe
    $me = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $deny = [Security.AccessControl.FileSystemAccessRule]::new($me, "Write", "Deny")
    $acl.AddAccessRule($deny)
    Set-Acl $exe $acl
    $r = Install "short" "/UPDATE"
    $acl.RemoveAccessRule($deny) | Out-Null
    Set-Acl $exe $acl
    Check "no wait when the file may not be written" (-not $r.Used -and $r.Waited -lt 2000)

    Remove-Item $exe
    $r = Install "short" "/UPDATE"
    Check "no wait without the file" (-not $r.Used -and $r.Waited -lt 2000)
    $r = Install "short" ""
    Check "a first installation does not wait" (-not $r.Used -and $r.Waited -lt 2000)
}
finally {
    Stop-User
    # A virus scanner can hold an exe for a moment after it ran.
    foreach ($try in 1..20) {
        Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
        if (-not (Test-Path $root)) { break }
        Start-Sleep -Milliseconds 250
    }
}
if ($failed) { throw "$failed checks failed" }
