; Ditto (Rust + GPUI) Windows per-user NSIS installer.
; Invoked by scripts/Build-Installer.ps1 with /DVERSION, /DSTAGE, /DOUTFILE,
; and optional /DNAME_SUFFIX (for non-colliding install tests).

Unicode true
RequestExecutionLevel user
SetCompressor /SOLID lzma

!include "MUI2.nsh"

!ifndef VERSION
  !error "VERSION is required"
!endif
!ifndef STAGE
  !error "STAGE is required"
!endif
!ifndef OUTFILE
  !define OUTFILE "Ditto-${VERSION}-setup.exe"
!endif
!ifndef NAME_SUFFIX
  !define NAME_SUFFIX ""
!endif

!define APP_NAME "Ditto${NAME_SUFFIX}"
!define APP_EXE "ditto.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}"

Name "${APP_NAME}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\${APP_NAME}"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"

!define MUI_ICON "..\resources\icon.ico"
!define MUI_UNICON "..\resources\icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Korean"

LangString RunningMessage ${LANG_ENGLISH} "Ditto is running. Close it and try again."
LangString RunningMessage ${LANG_KOREAN} "Ditto가 실행 중입니다. 앱을 종료한 뒤 다시 시도하세요."

; A running executable cannot be overwritten or deleted; prompt the user to close it first.
!macro ENSURE_APP_CLOSED UN
Function ${UN}EnsureAppClosed
  retry:
  IfFileExists "$INSTDIR\${APP_EXE}" 0 done
  ClearErrors
  Delete "$INSTDIR\${APP_EXE}"
  IfErrors 0 done
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(RunningMessage)" /SD IDCANCEL IDRETRY retry
  Abort
  done:
FunctionEnd
!macroend

!insertmacro ENSURE_APP_CLOSED ""
!insertmacro ENSURE_APP_CLOSED "un."

Section "Install"
  Call EnsureAppClosed

  SetOutPath "$INSTDIR"
  File /r "${STAGE}\*.*"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateShortcut "$SMPROGRAMS\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"

  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "Ditto"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Call un.EnsureAppClosed

  Delete "$SMPROGRAMS\${APP_NAME}.lnk"
  Delete "$DESKTOP\${APP_NAME}.lnk"
  RMDir /r "$INSTDIR"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  ; Clipboard history in %LOCALAPPDATA%\DittoRust is user data and is intentionally kept.
SectionEnd
