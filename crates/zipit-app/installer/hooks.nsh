; What Tauri's installer doesn't do by itself. Everything is for the current user only.

; Both programs contain the same engine. With a window of 32 MB, which is larger than both
; together, the second one costs almost nothing.
SetCompressorDictSize 32

!define ZIPIT_CLASSES "Software\Classes"
!define ZIPIT_TYPE "zipit.archive"
!define ZIPIT_FILES "${ZIPIT_CLASSES}\SystemFileAssociations"
!define ZIPIT_ABOUT "Software\zipit\Capabilities"

; Runs the macro DO for each type that zipit opens besides its own. Its name is what
; Explorer shows for such files if zipit is the default app.
!macro ZIPIT_EACH_TYPE DO
  !insertmacro ${DO} "zip" "ZIP archive"
  !insertmacro ${DO} "7z" "7z archive"
  !insertmacro ${DO} "rar" "RAR archive"
  !insertmacro ${DO} "tar" "TAR archive"
  !insertmacro ${DO} "gz" "GZ archive"
  !insertmacro ${DO} "tgz" "TGZ archive"
  !insertmacro ${DO} "bz2" "BZ2 archive"
  !insertmacro ${DO} "xz" "XZ archive"
  !insertmacro ${DO} "zst" "ZST archive"
  !insertmacro ${DO} "lz4" "LZ4 archive"
  !insertmacro ${DO} "br" "Brotli archive"
  !insertmacro ${DO} "lz" "LZ archive"
  !insertmacro ${DO} "lzma" "LZMA archive"
  !insertmacro ${DO} "z" "Z archive"
  !insertmacro ${DO} "iso" "Disc image"
  !insertmacro ${DO} "cab" "Cabinet"
  !insertmacro ${DO} "wim" "Windows image"
  !insertmacro ${DO} "cpio" "CPIO archive"
  !insertmacro ${DO} "deb" "Debian package"
  !insertmacro ${DO} "rpm" "RPM package"
  !insertmacro ${DO} "lzh" "LZH archive"
  !insertmacro ${DO} "lha" "LHA archive"
  !insertmacro ${DO} "arj" "ARJ archive"
!macroend

; An entry of the right-click menu for the files of KIND.
; Player: Explorer shows it for up to 100 selected files, not only for up to 15.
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

; What can be done with an archive. These stay even if another app opens such files.
!macro ZIPIT_ADD_MENUS TYPE
  !insertmacro ZIPIT_ADD_MENU "${ZIPIT_FILES}\.${TYPE}" "zipit.here" "Extract here" "--extract-here"
  !insertmacro ZIPIT_ADD_MENU "${ZIPIT_FILES}\.${TYPE}" "zipit.folder" "Extract to folder" "--extract-to-folder"
  !insertmacro ZIPIT_ADD_MENU "${ZIPIT_FILES}\.${TYPE}" "zipit.test" "Test" "--test"
!macroend
!macro ZIPIT_REMOVE_MENUS TYPE
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_FILES}\.${TYPE}" "zipit.here"
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_FILES}\.${TYPE}" "zipit.folder"
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_FILES}\.${TYPE}" "zipit.test"
!macroend

; Says that zipit can open these files. Which app does is the default value of the key
; ".TYPE" or the user's choice, and neither is ever written here.
!macro ZIPIT_ADD_TYPE TYPE NAME
  WriteRegStr HKCU "${ZIPIT_CLASSES}\zipit.${TYPE}" "" "${NAME}"
  WriteRegStr HKCU "${ZIPIT_CLASSES}\zipit.${TYPE}\DefaultIcon" "" "$INSTDIR\file.ico,0"
  WriteRegStr HKCU "${ZIPIT_CLASSES}\zipit.${TYPE}\shell\open\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" "%1"'
  WriteRegStr HKCU "${ZIPIT_CLASSES}\.${TYPE}\OpenWithProgids" "zipit.${TYPE}" ""
  WriteRegStr HKCU "${ZIPIT_ABOUT}\FileAssociations" ".${TYPE}" "zipit.${TYPE}"
  !insertmacro ZIPIT_ADD_MENUS "${TYPE}"
!macroend
!macro ZIPIT_REMOVE_TYPE TYPE NAME
  DeleteRegKey HKCU "${ZIPIT_CLASSES}\zipit.${TYPE}"
  DeleteRegValue HKCU "${ZIPIT_CLASSES}\.${TYPE}\OpenWithProgids" "zipit.${TYPE}"
  DeleteRegKey /ifempty HKCU "${ZIPIT_CLASSES}\.${TYPE}\OpenWithProgids"
  DeleteRegKey /ifempty HKCU "${ZIPIT_CLASSES}\.${TYPE}"
  !insertmacro ZIPIT_REMOVE_MENUS "${TYPE}"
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
  !insertmacro ZIPIT_ADD_MENU "${ZIPIT_CLASSES}\*" "zipit.packzip" "Pack as .zip" "--pack-zip"
  !insertmacro ZIPIT_ADD_MENU "${ZIPIT_CLASSES}\Directory" "zipit.packzip" "Pack as .zip" "--pack-zip"
  !insertmacro ZIPIT_ADD_MENU "${ZIPIT_CLASSES}\*" "zipit.checksum" "Checksum" "--checksum"
  !insertmacro ZIPIT_ADD_MENUS "zipit"
  !insertmacro ZIPIT_EACH_TYPE ZIPIT_ADD_TYPE

  ; Tauri would show the app's icon for archives.
  WriteRegStr HKCU "${ZIPIT_CLASSES}\${ZIPIT_TYPE}\DefaultIcon" "" "$INSTDIR\file.ico,0"

  ; Lists zipit in Windows' settings for default apps.
  WriteRegStr HKCU "${ZIPIT_ABOUT}" "ApplicationName" "zipit"
  WriteRegStr HKCU "${ZIPIT_ABOUT}" "ApplicationDescription" "Packs files into small archives and opens them again"
  WriteRegStr HKCU "${ZIPIT_ABOUT}" "ApplicationIcon" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr HKCU "${ZIPIT_ABOUT}\FileAssociations" ".zipit" "${ZIPIT_TYPE}"
  WriteRegStr HKCU "Software\RegisteredApplications" "zipit" "${ZIPIT_ABOUT}"
  !insertmacro ZIPIT_REFRESH_EXPLORER
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_CLASSES}\*" "zipit.pack"
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_CLASSES}\Directory" "zipit.pack"
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_CLASSES}\*" "zipit.packzip"
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_CLASSES}\Directory" "zipit.packzip"
  !insertmacro ZIPIT_REMOVE_MENU "${ZIPIT_CLASSES}\*" "zipit.checksum"
  !insertmacro ZIPIT_REMOVE_MENUS "zipit"
  !insertmacro ZIPIT_EACH_TYPE ZIPIT_REMOVE_TYPE
  ; On a new PC, nobody had entries here before.
  DeleteRegKey /ifempty HKCU "${ZIPIT_FILES}"
  DeleteRegValue HKCU "Software\RegisteredApplications" "zipit"
  DeleteRegKey HKCU "${ZIPIT_ABOUT}"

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
