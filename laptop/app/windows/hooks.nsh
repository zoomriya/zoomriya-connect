; ZOOMRIYA Connect's uninstaller, besides Tauri's own steps: before the files go,
; the box forgets this laptop and the app's data is deleted (`--uninstall`).
; Not when the installer updates the app: then everything stays.
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    nsExec::Exec 'taskkill /F /IM "${MAINBINARYNAME}.exe"'
    Pop $0
    nsExec::Exec '"$INSTDIR\${MAINBINARYNAME}.exe" --uninstall'
    Pop $0
  ${EndIf}
!macroend
