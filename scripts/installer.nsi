; ScreenCraft Windows installer (NSIS). Normally built through scripts\build-windows.ps1,
; which supplies CRT_PATH from the active Visual Studio toolchain and the release binaries.
; Installs per user (no administrator rights) into %LOCALAPPDATA%\Programs\ScreenCraft.

Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"

!ifndef VERSION
  !define VERSION "0.1.0"
!endif
!ifndef EXE_PATH
  !define EXE_PATH "..\target\release\screencraft.exe"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "ScreenCraft-Setup.exe"
!endif
!ifndef CLI_PATH
  !define CLI_PATH "..\target\release\screencraft-cli.exe"
!endif
!ifndef DESKTOP_PATH
  !define DESKTOP_PATH "..\target\release\screencraft-desktop.exe"
!endif
!ifndef STREAM_PATH
  !define STREAM_PATH "..\target\release\screencraft-stream.exe"
!endif
!ifndef BENCH_PATH
  !define BENCH_PATH "..\target\release\screencraft-bench.exe"
!endif
!ifndef ICON_PATH
  !define ICON_PATH "..\assets\icons\icon.ico"
!endif

Name "ScreenCraft"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\ScreenCraft"
InstallDirRegKey HKCU "Software\ScreenCraft" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
BrandingText "ScreenCraft ${VERSION}"

Icon "${ICON_PATH}"
UninstallIcon "${ICON_PATH}"
!define MUI_ICON "${ICON_PATH}"
!define MUI_UNICON "${ICON_PATH}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\ScreenCraft.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Start ScreenCraft"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

!ifndef NUMERIC_VERSION
  !define NUMERIC_VERSION "${VERSION}.0"
!endif
VIProductVersion "${NUMERIC_VERSION}"
VIAddVersionKey "ProductName" "ScreenCraft"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "ScreenCraft installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "MIT License"

Section "ScreenCraft"
  SetOutPath "$INSTDIR"
  File "/oname=ScreenCraft.exe" "${EXE_PATH}"
  File "/oname=screencraft-cli.exe" "${CLI_PATH}"
  File "/oname=screencraft-desktop.exe" "${DESKTOP_PATH}"
  File "/oname=screencraft-stream.exe" "${STREAM_PATH}"
  File "/oname=screencraft-bench.exe" "${BENCH_PATH}"
  ; A connected MCP client can still have the shared runtime mapped.
  ; NSIS preserves these DLL timestamps, so skip the same runtime on upgrade.
  SetOverwrite ifdiff
  File "${CRT_PATH}\vcruntime140.dll"
  File "${CRT_PATH}\msvcp140.dll"
  !if /FileExists "${CRT_PATH}\vcruntime140_1.dll"
    File "${CRT_PATH}\vcruntime140_1.dll"
  !endif
  SetOverwrite on
  File "..\LICENSE"
  File "..\THIRD-PARTY-NOTICES.md"
  File "/oname=ScreenCraft.ico" "${ICON_PATH}"

  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortCut "$SMPROGRAMS\ScreenCraft.lnk" "$INSTDIR\ScreenCraft.exe" "" "$INSTDIR\ScreenCraft.ico"
  CreateShortCut "$DESKTOP\ScreenCraft.lnk" "$INSTDIR\ScreenCraft.exe" "" "$INSTDIR\ScreenCraft.ico"

  WriteRegStr HKCU "Software\ScreenCraft" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ScreenCraft" "DisplayName" "ScreenCraft"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ScreenCraft" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ScreenCraft" "DisplayIcon" "$INSTDIR\ScreenCraft.ico"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ScreenCraft" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ScreenCraft" "InstallLocation" "$INSTDIR"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ScreenCraft" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ScreenCraft" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\ScreenCraft.exe"
  Delete "$INSTDIR\screencraft-cli.exe"
  Delete "$INSTDIR\screencraft-desktop.exe"
  Delete "$INSTDIR\screencraft-stream.exe"
  Delete "$INSTDIR\screencraft-bench.exe"
  Delete "$INSTDIR\vcruntime140.dll"
  Delete "$INSTDIR\vcruntime140_1.dll"
  Delete "$INSTDIR\msvcp140.dll"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.md"
  Delete "$INSTDIR\ScreenCraft.ico"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\ScreenCraft.lnk"
  Delete "$DESKTOP\ScreenCraft.lnk"
  ; Leave a different installation's startup entry or a customized command alone.
  ClearErrors
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "ScreenCraft"
  ${IfNot} ${Errors}
  ${AndIf} $0 == '"$INSTDIR\ScreenCraft.exe" --startup'
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "ScreenCraft"
  ${EndIf}
  DeleteRegKey HKCU "Software\ScreenCraft"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ScreenCraft"
  ; recordings in %USERPROFILE%\ScreenCraft Projects are left untouched
SectionEnd
