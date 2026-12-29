; Changes to the installer that Tauri makes.
;
; Its default folder is %LOCALAPPDATA%\LocalForge. The user's notes are already there, in
; "localforge", and Windows does not tell the two names apart. So the program goes to the
; folder that Windows suggests for programs of one user.

!macro LF_PROGRAM_FOLDER
  ${If} $INSTDIR == "$LOCALAPPDATA\LocalForge"
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\LocalForge"
  ${EndIf}
!macroend

; Before the first page, so that the page with the folder shows the right one.
!define MUI_CUSTOMFUNCTION_GUIINIT LfGuiInit
Function LfGuiInit
  !insertmacro LF_PROGRAM_FOLDER
FunctionEnd

; A silent installation has no pages.
!macro NSIS_HOOK_PREINSTALL
  !insertmacro LF_PROGRAM_FOLDER
  SetOutPath $INSTDIR
!macroend

; Leave nothing behind but the notes, chats and settings in %LOCALAPPDATA%\localforge.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    ; What the browser part stores, and the place of the window.
    RMDir /r "$LOCALAPPDATA\${BUNDLEID}"
    RMDir /r "$APPDATA\${BUNDLEID}"
    DeleteRegKey HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${MANUKEY}"
  ${EndIf}
!macroend
