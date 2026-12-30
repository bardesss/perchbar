; Runs inside Tauri's installer and uninstaller.

!include LogicLib.nsh

; How often an update looks whether perchbar.exe is free. With 0.2 s in between
; and the time a look takes, this is about 30 s. The restart helper
; (app/src/update/helper.rs) waits longer. The test sets another number.
!ifndef PERCHBAR_WAIT_LOOKS
  !define PERCHBAR_WAIT_LOOKS 100
!endif

; Tauri closes Perchbar before it copies the new one, but a silent installer
; ends when a process that it may not close uses perchbar.exe. While an x64
; Perchbar runs on an ARM PC, the Windows service XtaCache is one, and it lets
; go a moment after Perchbar has ended. The updater ends Perchbar just after it
; starts the installer, so an update waits for that. After the last look Tauri's
; own check decides. Tested by scripts/test-update-hook.ps1.
!macro NSIS_HOOK_PREINSTALL
  ${If} $UpdateMode = 1
    Push $0 ; result
    Push $1 ; session of the Restart Manager
    Push $2 ; not used, a call needs a place for it
    Push $3 ; reasons why processes cannot be closed
    Push $4 ; number of the look

    ${For} $4 1 ${PERCHBAR_WAIT_LOOKS}
      ; A new session for each look. In an old one, a process that let go of the
      ; file stays in the list until it ends, and XtaCache does not end.
      System::Call 'rstrtmgr::RmStartSession(*i .r1, i 0, w .r2) i .r0'
      ${If} $0 != 0
        ${Break}
      ${EndIf}
      System::Call 'rstrtmgr::RmRegisterResources(i r1, i 1, *w s, i 0, p 0, i 0, p 0)' "$INSTDIR\${MAINBINARYNAME}.exe"
      System::Call 'rstrtmgr::RmGetList(i r1, *i .r2, *i 0, p 0, *i .r3) i .r0'
      System::Call 'rstrtmgr::RmEndSession(i r1)'
      IntOp $3 $3 & 1 ; RmRebootReasonPermissionDenied
      ${If} $0 <> 234 ; ERROR_MORE_DATA, somebody uses it
      ${OrIf} $3 = 0
        ${Break}
      ${EndIf}
      Sleep 200
    ${Next}

    Pop $4
    Pop $3
    Pop $2
    Pop $1
    Pop $0
  ${EndIf}
!macroend

; Tauri's uninstaller deletes only Tauri's own folders, named after the bundle
; id; Perchbar keeps its data in %APPDATA%\Perchbar.
; Tested by scripts/test-uninstall-hook.ps1.

; The test sets another folder.
!ifndef PERCHBAR_DATA
  !define PERCHBAR_DATA "$APPDATA\Perchbar"
!endif

!macro NSIS_HOOK_POSTUNINSTALL
  ; The same condition as for Tauri's own folders: "Delete the application
  ; data" is ticked, or /DELETEAPPDATA is passed, and this is not an update.
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    SetShellVarContext current
    ${If} $APPDATA != ""
      Push "${PERCHBAR_DATA}"
      Call un.DeleteTree
    ${EndIf}
  ${EndIf}
!macroend

; Deletes the file or folder whose path is on the stack. Of a link to a folder
; only the link goes. `RMDir /r` would also empty the folder it points to.
Function un.DeleteTree
  Exch $0 ; path
  Push $1 ; search handle
  Push $2 ; name found
  Push $3 ; attributes
  Push $4

  System::Call 'kernel32::GetFileAttributesW(w r0) i .r3'
  ${If} $3 <> -1 ; it exists
    IntOp $4 $3 & 0x10 ; FILE_ATTRIBUTE_DIRECTORY
    ${If} $4 = 0
      Delete "$0"
    ${Else}
      IntOp $4 $3 & 0x400 ; FILE_ATTRIBUTE_REPARSE_POINT
      ${If} $4 = 0
        FindFirst $1 $2 "$0\*.*"
        ${DoWhile} $2 != ""
          ${If} $2 != "."
          ${AndIf} $2 != ".."
            Push "$0\$2"
            Call un.DeleteTree
          ${EndIf}
          FindNext $1 $2
        ${Loop}
        FindClose $1
        RMDir "$0"
      ${Else}
        ; Removes a link, never what is in the folder behind it.
        System::Call 'kernel32::RemoveDirectoryW(w r0)'
      ${EndIf}
    ${EndIf}
  ${EndIf}

  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
FunctionEnd