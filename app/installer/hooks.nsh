; Runs inside Tauri's uninstaller. Tauri deletes only its own folders, named
; after the bundle id; Perchbar keeps its data in %APPDATA%\Perchbar.
; Tested by scripts/test-uninstall-hook.ps1.

!include LogicLib.nsh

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