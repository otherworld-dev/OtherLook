; OtherLook installer hooks (Tauri NSIS bundler).
;
; otherlook-mcp.exe is started by Claude Code, Claude Desktop or OtherBench, not by OtherLook,
; so the bundler's own "is the app running?" check doesn't see it, and a running copy locks
; the file: writing the new one fails with "Error opening file for writing". Ending it isn't
; enough, as those apps start it again straight away. Windows does let a running program be
; renamed, though, so the installer moves the running copy aside (otherlook-mcp.exe.old, or
; otherlook-mcp.exe.<n>.old when an older one is still there) and writes the new one in its
; place: what's running carries on, and the next start gets the new version. OtherLook
; deletes the moved-aside copies when it next starts (updates::remove_replaced_mcp), and so
; does the next install. Only if the rename fails too does it end the copies running from
; this folder, try again for a few seconds, and then ask the user to quit the app using it.
;
; Updates install quietly (/S). Hooks run in every mode, the quiet one included: they are
; part of the Install section, not of a page. In quiet mode the question is answered Cancel.

Var OlMcpAside
Var OlMcpTry
Var OlMcpFind
Var OlMcpName

!define OLMCP_BUSY "OtherLook's mail tools (otherlook-mcp.exe) are in use by another app, such as OtherBench or Claude.$\r$\n$\r$\nQuit that app, then click Retry."

; Delete otherlook-mcp.exe from $INSTDIR, waiting up to 5 s for it to close after ending it;
; it is still there if that failed. (Callers test for the file, not the error flag: LogicLib's
; ${Errors} test clears the flag, so the loop's own test leaves it clear.) Only copies run
; from this install folder are ended, never another install's or a development build's.
; Full paths, so a program planted elsewhere on the search path is never run.
!macro OTHERLOOK_END_MCP
  StrCpy $OlMcpTry 0
  ${Do}
    nsExec::Exec `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "Get-CimInstance Win32_Process -Filter \"Name='otherlook-mcp.exe'\" | Where-Object { $$_.ExecutablePath -like '$INSTDIR\*' } | ForEach-Object { Stop-Process -Id $$_.ProcessId -Force }"`
    Pop $0
    Sleep 500
    ClearErrors
    Delete "$INSTDIR\otherlook-mcp.exe"
    ${IfNot} ${Errors}
      ${Break}
    ${EndIf}
    IntOp $OlMcpTry $OlMcpTry + 1
  ${LoopUntil} $OlMcpTry >= 10
!macroend

; Clear the way for the new otherlook-mcp.exe: delete the old one, or move it aside if it is
; running, or end it; and if all of that fails, ask the user to quit the app using it.
!macro OTHERLOOK_FREE_MCP
  ; Copies moved aside by an earlier install whose programs have since stopped.
  Delete "$INSTDIR\otherlook-mcp.exe.old"
  Delete "$INSTDIR\otherlook-mcp.exe.*.old"
  ${Do}
    ${IfNot} ${FileExists} "$INSTDIR\otherlook-mcp.exe"
      ${Break}
    ${EndIf}
    ClearErrors
    Delete "$INSTDIR\otherlook-mcp.exe"
    ${IfNot} ${Errors}
      ${Break}
    ${EndIf}
    ; Running: move it aside under the first free name.
    StrCpy $OlMcpAside "$INSTDIR\otherlook-mcp.exe.old"
    StrCpy $OlMcpTry 0
    ${While} ${FileExists} $OlMcpAside
      IntOp $OlMcpTry $OlMcpTry + 1
      StrCpy $OlMcpAside "$INSTDIR\otherlook-mcp.exe.$OlMcpTry.old"
    ${EndWhile}
    ClearErrors
    Rename "$INSTDIR\otherlook-mcp.exe" $OlMcpAside
    ${IfNot} ${Errors}
      ${Break}
    ${EndIf}
    !insertmacro OTHERLOOK_END_MCP
    ${IfNot} ${FileExists} "$INSTDIR\otherlook-mcp.exe"
      ${Break}
    ${EndIf}
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${OLMCP_BUSY}" /SD IDCANCEL IDRETRY +2
    Abort "${OLMCP_BUSY}"
  ${Loop}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro OTHERLOOK_FREE_MCP
!macroend

; After an update OtherLook installed while it was open (it was idle, or the user chose
; Restart now), start it again so it comes back where the user was (src-tauri/src/updates.rs).
; OtherLook asks for this by setting OTHERLOOK_UPDATE_RELAUNCH=1 in its own environment just
; before it starts the installer, which inherits it. An update installed as the user quit
; leaves it unset, and so does anyone running the installer by hand: then nothing starts.
!macro NSIS_HOOK_POSTINSTALL
  ; Windows caches a shortcut's icon by the program's path, which an update keeps, so the
  ; Start menu, desktop and taskbar would go on showing the previous version's icon. Tell the
  ; shell icons have changed (SHCNE_ASSOCCHANGED), which makes it read them afresh.
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  ReadEnvStr $0 OTHERLOOK_UPDATE_RELAUNCH
  ${If} $0 == "1"
    nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" "--restored-after-update"
  ${EndIf}
!macroend

; Uninstalling (and the uninstall an update runs first): the same, except that a copy still
; running is moved out to %TEMP% rather than beside the new one, so the install folder can
; go. Windows clears it from there; a Cancel leaves it in place and uninstalls the rest.
!macro OTHERLOOK_MCP_TO_TEMP FILE
  ${If} ${FileExists} "${FILE}"
    ClearErrors
    Delete "${FILE}"
    ${If} ${Errors}
      GetTempFileName $OlMcpAside
      Delete $OlMcpAside
      ClearErrors
      Rename "${FILE}" "$OlMcpAside.old"
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  FindFirst $OlMcpFind $OlMcpName "$INSTDIR\otherlook-mcp.exe.*old"
  ${DoWhile} $OlMcpName != ""
    !insertmacro OTHERLOOK_MCP_TO_TEMP "$INSTDIR\$OlMcpName"
    FindNext $OlMcpFind $OlMcpName
  ${Loop}
  FindClose $OlMcpFind
  ${Do}
    !insertmacro OTHERLOOK_MCP_TO_TEMP "$INSTDIR\otherlook-mcp.exe"
    ${IfNot} ${FileExists} "$INSTDIR\otherlook-mcp.exe"
      ${Break}
    ${EndIf}
    !insertmacro OTHERLOOK_END_MCP
    ${IfNot} ${FileExists} "$INSTDIR\otherlook-mcp.exe"
      ${Break}
    ${EndIf}
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${OLMCP_BUSY}" /SD IDCANCEL IDRETRY +2
    ${Break}
  ${Loop}
!macroend
