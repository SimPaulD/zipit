; What Tauri's installer doesn't do by itself. Everything is for the current user only.

!define ZIPIT_CLASSES "Software\Classes"
!define ZIPIT_TYPE "zipit.archive"
!define ZIPIT_HERE "${ZIPIT_CLASSES}\SystemFileAssociations\.zipit"

; An entry of the right-click menu for the files of KIND.
; Player: Explorer runs it for any number of selected files, not only for up to 15.
!macro ZIPIT_ADD_MENU KIND NAME LABEL OPTION
  WriteRegStr HKCU "${KIND}\shell\${NAME}" "" "${LABEL}"
  WriteRegStr HKCU "${KIND}\shell\${NAME}" "Icon" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr HKCU "${KIND}\shell\${NAME}" "MultiSelectModel" "Player"
  WriteRegStr HKCU "${KIND}\shell\${NAME}\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" ${OPTION} "%1"'
!macroend

; Other programs may have entries there too, so only empty keys go.
!macro ZIPIT_REMOVE_MENU KIND NAME
  DeleteRegKey HKCU "${KIND}\shell\${NAME}"
  DeleteRegKey /ifempty HKCU "${KIND}\shell"
  DeleteRegKey /ifempty HKCU "${KIND}"
!macroend

!macro ZIPIT_REFRESH_EXPLORER
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

; The app that opened .zipit files before zipit was installed for the first time.
Var ZipitOlderApp

; Only reads, because the installation can still be cancelled after this.
!macro NSIS_HOOK_PREINSTALL
  ReadRegStr $ZipitOlderApp HKCU "${ZIPIT_CLASSES}\.zipit" "${ZIPIT_TYPE}_backup"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Tauri has just noted which app opened .zipit files until now. When zipit is installed
  ; over itself, that is zipit.
  ReadRegStr $R0 HKCU "${ZIPIT_CLASSES}\.zipit" "${ZIPIT_TYPE}_backup"
  ${If} $R0 == "${ZIPIT_TYPE}"
    WriteRegStr HKCU "${ZIPIT_CLASSES}\.zipit" "${ZIPIT_TYPE}_backup" "$ZipitOlderApp"
  ${EndIf}

  !insertmacro ZIPIT_ADD_MENU "${ZIPIT_CLASSES}\*" "zipit.pack" "Pack with zipit" "--pack"
  !insertmacro ZIPIT_ADD_MENU "${ZIPIT_CLASSES}\Directory" "zipit.pack" "Pack with zipit" "--pack"
  ; Here they stay even if another app opens .zipit files.
  !insertmacro ZIPIT_ADD_MENU "${ZIPIT_HERE}" "zipit.here" "Extract here" "--extract-here"
  !insertmacro ZIPIT_ADD_MENU "${ZIPIT_HERE}" "zipit.folder" "Extract to folder" "--extract-to-folder"

  ; Tauri would show the app's icon for archives.
  WriteRegStr HKCU "${ZIPIT_CLASSES}\${ZIPIT_TYPE}\DefaultIcon" "" "$INSTDIR\file.ico,0"

  ; Lists zipit in Windows' settings for default apps.
  WriteRegStr HKCU "Software\zipit\Capabilities" "ApplicationName" "zipit"
  WriteRegStr HKCU "Software\zipit\Capabilities" "ApplicationDescription" "Packs files into small archives and opens them again"
  WriteRegStr HKCU "Software\zipit\Capabilities" "ApplicationIcon" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr HKCU "Software\zipit\Capabilities\FileAssociations" ".zipit" "${ZIPIT_TYPE}"
  WriteRegStr HKCU "Software\RegisteredApplications" "zipit" "Software\zipit\Capabilities"
  !insertmacro ZIPIT_REFRESH_EXPLORER
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_CLASSES}\*" "zipit.pack"
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_CLASSES}\Directory" "zipit.pack"
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_HERE}" "zipit.here"
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_HERE}" "zipit.folder"
  DeleteRegValue HKCU "Software\RegisteredApplications" "zipit"
  DeleteRegKey HKCU "Software\zipit\Capabilities"

  ; Tauri has put the older app back, but leaves its own notes.
  DeleteRegValue HKCU "${ZIPIT_CLASSES}\.zipit" "${ZIPIT_TYPE}_backup"
  ReadRegStr $R0 HKCU "${ZIPIT_CLASSES}\.zipit" ""
  ${If} $R0 == ""
    DeleteRegValue HKCU "${ZIPIT_CLASSES}\.zipit" ""
  ${EndIf}
  DeleteRegKey /ifempty HKCU "${ZIPIT_CLASSES}\.zipit"

  ${If} $UpdateMode <> 1
    DeleteRegKey HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${MANUKEY}"
    ; The cache of the browser component, and what selected files leave behind after a crash.
    RMDir /r "$LOCALAPPDATA\${BUNDLEID}"
    RMDir /r "$TEMP\zipit-selected"
    ; The theme. An update may run this too, so it goes only if the box was ticked.
    ${If} $DeleteAppDataCheckboxState = 1
      Delete "$APPDATA\zipit\settings.json"
      RMDir "$APPDATA\zipit"
    ${EndIf}
  ${EndIf}
  !insertmacro ZIPIT_REFRESH_EXPLORER
!macroend
