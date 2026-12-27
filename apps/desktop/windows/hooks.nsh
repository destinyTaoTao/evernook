; All checks precede Tauri's silent process-shutdown path. Do not close host sessions.
!macro RefuseInstall zh en
  ${If} $LANGUAGE == 2052
    StrCpy $R4 "${zh}"
  ${Else}
    StrCpy $R4 "${en}"
  ${EndIf}
  IfSilent +2
  MessageBox MB_OK|MB_ICONSTOP "$R4"
  SetErrorLevel 2
  Abort "$R4"
!macroend

!macro RequireIdle file
  ${If} ${FileExists} "$INSTDIR\${file}"
    ; OPEN_EXISTING, GENERIC_WRITE without truncation. A mapped executable refuses this handle.
    System::Call 'kernel32::CreateFileW(w "$INSTDIR\${file}", i 0x40000000, i 0, p 0, i 3, i 0, p 0) p .r0'
    ${If} $0 == -1
      !insertmacro RefuseInstall "请从托盘退出忆栖并关闭使用忆栖的 MCP 会话，然后重试。" "Quit EverNook from the tray and close its MCP sessions before retrying."
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p r0)'
  ${EndIf}
!macroend

!macro CheckRunning
  Push $0
  !insertmacro RequireIdle "${MAINBINARYNAME}.exe"
  !insertmacro RequireIdle "core\EverNookCore.exe"
  !insertmacro RequireIdle "core\evernook-mcp.exe"
  Pop $0
!macroend

!macro NSIS_HOOK_PREINSTALL
  Push $R0
  Push $R1
  Push $R2
  ReadRegStr $R2 SHCTX "${UNINSTKEY}" "InstallLocation"
  ${If} $R2 != ""
  ${AndIf} $R2 != '$\"$INSTDIR$\"'
    !insertmacro RefuseInstall "请在原安装目录升级。如需改变位置，请先卸载原程序，记忆会保留。" "Upgrade in the original folder. To move, uninstall the app first. Your memory is retained."
  ${EndIf}
  ${If} $INSTDIR == "$LOCALAPPDATA\EverNookData-0.6"
  ${OrIf} $INSTDIR == "$LOCALAPPDATA\EverNookData"
  ${OrIf} ${FileExists} "$INSTDIR\evernook.sqlite3"
    !insertmacro RefuseInstall "程序文件与记忆必须分开存放。请选择其他文件夹。" "Keep the application separate from your memory directory."
  ${EndIf}
  ${If} $R2 != '$\"$INSTDIR$\"'
  ${OrIfNot} ${FileExists} "$INSTDIR\uninstall.exe"
    ; A fresh destination must be empty, including hidden entries.
    FindFirst $R0 $R1 "$INSTDIR\*"
    ${DoWhile} $R1 != ""
      ${If} $R1 != "."
      ${AndIf} $R1 != ".."
        FindClose $R0
        !insertmacro RefuseInstall "请选择空文件夹安装忆栖，勿选择记忆目录。" "Choose an empty folder, separate from your memory directory."
      ${EndIf}
      FindNext $R0 $R1
    ${Loop}
    FindClose $R0
  ${EndIf}
  Pop $R2
  Pop $R1
  Pop $R0
  !insertmacro CheckRunning
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro CheckRunning
!macroend
