Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "WinVer.nsh"
!include "x64.nsh"
!ifndef PACKAGE_VERSION
!error "PACKAGE_VERSION is required"
!endif
!ifndef PAYLOAD_DIR
!error "PAYLOAD_DIR is required"
!endif
!ifndef OUTPUT_FILE
!error "OUTPUT_FILE is required"
!endif

Name "Handy Desk Desktop (unsigned)"
OutFile "${OUTPUT_FILE}"
InstallDir "$PROGRAMFILES64\Handy Desk"
RequestExecutionLevel admin
ManifestSupportedOS all
SetCompressor /SOLID zlib
ShowInstDetails show
ShowUninstDetails show
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Handy Desk"
!define MUI_WELCOMEPAGE_TEXT "This unsigned build installs Handy Desk and registers a LocalSystem service for hosting. The controller and settings open with standard user permissions. Managing the LocalSystem host service requires administrator approval. Signed virtual display driver files are included; the driver is installed on demand for an authorized virtual display request or headless session. Program-scoped inbound TCP and UDP firewall rules are installed and removed with the host. Close the application before removal. Device identity and configuration are preserved on uninstall."
!macro AddSunshineFirewall Protocol
  ClearErrors
  StrCpy $0 -1
  ExecWait '"$SYSDIR\netsh.exe" advfirewall firewall add rule name="Handy Desk Sunshine ${Protocol}" dir=in action=allow program="$INSTDIR\sunshine\sunshine.exe" protocol=${Protocol} enable=yes profile=any' $0
  ${If} ${Errors}
  ${OrIf} $0 != 0
    SetErrorLevel 1
    Abort "Could not install the ${Protocol} streaming firewall rule. Uninstall before retrying."
  ${EndIf}
!macroend
!macro RemoveSunshineFirewall Protocol
  ClearErrors
  ExecWait '"$SYSDIR\netsh.exe" advfirewall firewall delete rule name="Handy Desk Sunshine ${Protocol}" program="$INSTDIR\sunshine\sunshine.exe" protocol=${Protocol}' $1
  ${If} ${Errors}
    SetErrorLevel 1
    Abort "Could not launch streaming firewall cleanup. Retry uninstall."
  ${EndIf}
  ${If} $1 != 0
    DetailPrint "Sunshine ${Protocol} firewall cleanup returned $1 (the rule may already be absent)."
  ${EndIf}
!macroend
!macro RemovePackageExecutable File
  StrCpy $0 20
  ${Do}
    Delete "$INSTDIR\${File}"
    ${IfNot} ${FileExists} "$INSTDIR\${File}"
      ${ExitDo}
    ${EndIf}
    Sleep 250
    IntOp $0 $0 - 1
  ${LoopWhile} $0 > 0
  ${If} ${FileExists} "$INSTDIR\${File}"
    SetErrorLevel 1
    Abort "Could not remove ${File}. Close Handy Desk and retry the uninstall."
  ${EndIf}
  ClearErrors
!macroend
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${PAYLOAD_DIR}\LICENCE"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  SetShellVarContext all
  IfFileExists "$INSTDIR\handy-desk.exe" 0 fresh_install
    MessageBox MB_ICONSTOP "An existing Handy Desk installation was found. Uninstall it first; identity and configuration are preserved."
    Abort
  fresh_install:
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "This beta requires Windows 11 x86_64."
    Abort
  ${EndIf}
  ReadEnvStr $0 "PROCESSOR_ARCHITEW6432"
  ${If} $0 == ""
    ReadEnvStr $0 "PROCESSOR_ARCHITECTURE"
  ${EndIf}
  ${If} $0 != "AMD64"
    MessageBox MB_ICONSTOP "Only x86_64 Windows is supported by this beta."
    Abort
  ${EndIf}
  ${IfNot} ${AtLeastWin11}
    MessageBox MB_ICONSTOP "This beta requires Windows build 22000 or newer."
    Abort
  ${EndIf}
FunctionEnd

Section "Handy Desk Desktop"
  SetShellVarContext all
  SetRegView 64
  SetOutPath "$INSTDIR"
  ClearErrors
  File "${PAYLOAD_DIR}\handy-desk.exe"
  File "${PAYLOAD_DIR}\LICENCE"
  File "${PAYLOAD_DIR}\THIRD_PARTY_NOTICES.txt"
  File "${PAYLOAD_DIR}\GPUI-LICENSE-APACHE.txt"
  File "${PAYLOAD_DIR}\MAPLE-FONT-OFL.txt"
  File "${PAYLOAD_DIR}\README.txt"
  File "${PAYLOAD_DIR}\build-info.json"
  File "${PAYLOAD_DIR}\dependencies.txt"
  SetOutPath "$INSTDIR\sunshine"
  File /r "${PAYLOAD_DIR}\sunshine\*"
  SetOutPath "$INSTDIR\mtt_vdd"
  File "${PAYLOAD_DIR}\mtt_vdd\MttVDD.inf"
  File "${PAYLOAD_DIR}\mtt_vdd\MttVDD.dll"
  File "${PAYLOAD_DIR}\mtt_vdd\mttvdd.cat"
  File "${PAYLOAD_DIR}\mtt_vdd\vdd_settings.xml"
  File "${PAYLOAD_DIR}\mtt_vdd\VDD-LICENSE-MIT.txt"
  File "${PAYLOAD_DIR}\mtt_vdd\driver-source.json"
  SetOutPath "$INSTDIR\usbmmidd_v2"
  File "${PAYLOAD_DIR}\usbmmidd_v2\License.txt"
  File "${PAYLOAD_DIR}\usbmmidd_v2\idd_instructions.txt"
  File "${PAYLOAD_DIR}\usbmmidd_v2\usbmmidd.cat"
  File "${PAYLOAD_DIR}\usbmmidd_v2\usbmmIdd.inf"
  File "${PAYLOAD_DIR}\usbmmidd_v2\driver-source.json"
  SetOutPath "$INSTDIR\usbmmidd_v2\x64"
  File "${PAYLOAD_DIR}\usbmmidd_v2\x64\usbmmIdd.dll"
  SetOutPath "$INSTDIR"
  ${If} ${Errors}
    SetErrorLevel 1
    Abort "Could not install all package files."
  ${EndIf}
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  ExecWait '$\"$INSTDIR\handy-desk.exe$\" --install-service-only' $0
  ${If} $0 != 0
    MessageBox MB_ICONSTOP "Host service registration failed (code $0). Files have been retained for diagnosis. No driver or firewall changes were requested."
    SetErrorLevel 1
    Abort
  ${EndIf}
  ; The configured direct port can change, so scope by this executable, not a fixed port.
  ClearErrors
  StrCpy $0 -1
  ExecWait '"$SYSDIR\netsh.exe" advfirewall firewall add rule name="Handy Desk Host TCP" dir=in action=allow program="$INSTDIR\handy-desk.exe" protocol=TCP enable=yes profile=any' $0
  ${If} ${Errors}
    StrCpy $0 -1
  ${EndIf}
  ${If} $0 != 0
    SetErrorLevel 1
    Abort "Could not install the program-scoped TCP firewall rule. Uninstall before retrying."
  ${EndIf}
  ClearErrors
  StrCpy $0 -1
  ExecWait '"$SYSDIR\netsh.exe" advfirewall firewall add rule name="Handy Desk Host UDP" dir=in action=allow program="$INSTDIR\handy-desk.exe" protocol=UDP enable=yes profile=any' $0
  ${If} ${Errors}
    StrCpy $0 -1
  ${EndIf}
  ${If} $0 != 0
    ExecWait '"$SYSDIR\netsh.exe" advfirewall firewall delete rule name="Handy Desk Host TCP" program="$INSTDIR\handy-desk.exe" protocol=TCP' $1
    SetErrorLevel 1
    Abort "Could not install the program-scoped UDP firewall rule. Uninstall before retrying."
  ${EndIf}
  !insertmacro AddSunshineFirewall TCP
  !insertmacro AddSunshineFirewall UDP
  CreateDirectory "$SMPROGRAMS\Handy Desk"
  CreateShortcut "$SMPROGRAMS\Handy Desk\Handy Desk.lnk" "$INSTDIR\handy-desk.exe"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayName" "Handy Desk Desktop (unsigned)"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayVersion" "${PACKAGE_VERSION}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "UninstallString" '$\"$INSTDIR\Uninstall.exe$\"'
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  SetShellVarContext all
  SetRegView 64
  ClearErrors
  StrCpy $0 -1
  ExecWait '$\"$INSTDIR\handy-desk.exe$\" --uninstall-service-only' $0
  ${If} ${Errors}
  ${OrIf} $0 != 0
    MessageBox MB_ICONSTOP "Host service removal failed (code $0). Files and configuration have been retained."
    SetErrorLevel 1
    Abort
  ${EndIf}
  ClearErrors
  ExecWait '"$SYSDIR\netsh.exe" advfirewall firewall delete rule name="Handy Desk Host TCP" program="$INSTDIR\handy-desk.exe" protocol=TCP' $1
  ${If} ${Errors}
    SetErrorLevel 1
    Abort "Could not launch firewall cleanup. Package files have been retained; retry uninstall."
  ${EndIf}
  ${If} $1 != 0
    DetailPrint "TCP firewall cleanup returned $1 (the rule may already be absent)."
  ${EndIf}
  ClearErrors
  ExecWait '"$SYSDIR\netsh.exe" advfirewall firewall delete rule name="Handy Desk Host UDP" program="$INSTDIR\handy-desk.exe" protocol=UDP' $1
  ${If} ${Errors}
    SetErrorLevel 1
    Abort "Could not launch firewall cleanup. Package files have been retained; retry uninstall."
  ${EndIf}
  ${If} $1 != 0
    DetailPrint "UDP firewall cleanup returned $1 (the rule may already be absent)."
  ${EndIf}
  !insertmacro RemoveSunshineFirewall TCP
  !insertmacro RemoveSunshineFirewall UDP
  !insertmacro RemovePackageExecutable "sunshine\sunshine.exe"
  !insertmacro RemovePackageExecutable "handy-desk.exe"
  Delete "$SMPROGRAMS\Handy Desk\Handy Desk.lnk"
  RMDir "$SMPROGRAMS\Handy Desk"
  Delete "$INSTDIR\LICENCE"
  Delete "$INSTDIR\THIRD_PARTY_NOTICES.txt"
  Delete "$INSTDIR\GPUI-LICENSE-APACHE.txt"
  Delete "$INSTDIR\MAPLE-FONT-OFL.txt"
  Delete "$INSTDIR\README.txt"
  Delete "$INSTDIR\build-info.json"
  Delete "$INSTDIR\dependencies.txt"
  Delete "$INSTDIR\sunshine\zlib1.dll"
  Delete "$INSTDIR\sunshine\SUNSHINE-LICENSE.txt"
  Delete "$INSTDIR\sunshine\SUNSHINE-NOTICE.txt"
  Delete "$INSTDIR\sunshine\SUNSHINE-SOURCE.md"
  Delete "$INSTDIR\sunshine\MOONLIGHT-LICENSE.txt"
  Delete "$INSTDIR\sunshine\assets\shaders\directx\*.hlsl"
  Delete "$INSTDIR\sunshine\assets\shaders\directx\include\*.hlsl"
  RMDir "$INSTDIR\sunshine\assets\shaders\directx\include"
  RMDir "$INSTDIR\sunshine\assets\shaders\directx"
  RMDir "$INSTDIR\sunshine\assets\shaders"
  RMDir "$INSTDIR\sunshine\assets"
  RMDir "$INSTDIR\sunshine"
  Delete "$INSTDIR\mtt_vdd\MttVDD.inf"
  Delete "$INSTDIR\mtt_vdd\MttVDD.dll"
  Delete "$INSTDIR\mtt_vdd\mttvdd.cat"
  Delete "$INSTDIR\mtt_vdd\vdd_settings.xml"
  Delete "$INSTDIR\mtt_vdd\VDD-LICENSE-MIT.txt"
  Delete "$INSTDIR\mtt_vdd\driver-source.json"
  RMDir "$INSTDIR\mtt_vdd"
  Delete "$INSTDIR\usbmmidd_v2\License.txt"
  Delete "$INSTDIR\usbmmidd_v2\idd_instructions.txt"
  Delete "$INSTDIR\usbmmidd_v2\usbmmidd.cat"
  Delete "$INSTDIR\usbmmidd_v2\usbmmIdd.inf"
  Delete "$INSTDIR\usbmmidd_v2\driver-source.json"
  Delete "$INSTDIR\usbmmidd_v2\x64\usbmmIdd.dll"
  RMDir "$INSTDIR\usbmmidd_v2\x64"
  RMDir "$INSTDIR\usbmmidd_v2"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
SectionEnd
