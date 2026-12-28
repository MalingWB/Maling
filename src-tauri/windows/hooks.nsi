; Uninstall hook for the Gold Band NSIS installer
; (wired through bundle.windows.nsis.installerHooks in tauri.conf.json).
;
; Workflow-generation sessions ("Forge") run in an app-owned directory under the user's Gold Band
; home: <home>\.gold-band\projects\<project>\forge-workspace, where <home> is the user profile or
; %GOLD_BAND_HOME%. It holds nothing but a README, so it goes with the other app data when the
; user ticks "delete app data" on uninstall. Everything else under .gold-band (projects, tasks,
; templates) is the user's work and is kept, as it always was.

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    SetShellVarContext current
    ReadEnvStr $R8 "GOLD_BAND_HOME"
    ${If} $R8 == ""
      StrCpy $R8 "$PROFILE"
    ${EndIf}
    StrCpy $R9 "$R8\.gold-band\projects"
    FindFirst $R7 $R6 "$R9\*"
    ${DoUntil} $R6 == ""
      ${If} ${FileExists} "$R9\$R6\forge-workspace\."
        RmDir /r "$R9\$R6\forge-workspace"
      ${EndIf}
      FindNext $R7 $R6
    ${Loop}
    FindClose $R7
  ${EndIf}
!macroend
