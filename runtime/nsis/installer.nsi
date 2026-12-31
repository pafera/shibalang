; Part of the runtime library of shibalang: RUNTIME-EXCEPTION.md says what an installer with it
; may be licensed under.
; The part of the installer that is the same for all programs. `shibac bundle` writes above it:
; the defines, the hooks of the project, and the macros EACH_LANGUAGE, INSTALL_FILES,
; CLOSE_PROGRAMS and DELETE_FILES.
; Names that hooks may use (variables, defines, the macro CheckIfAppIsRunning) are those of
; Tauri's installer, as are the folders, the registry keys and the command line.

Var InstallerArgs
Var PassiveMode    ; /P: shows only the progress
Var UpdateMode     ; /UPDATE: keeps shortcuts, asks nothing
Var NoShortcutMode ; /NS
Var DeleteAppDataCheckboxState ; /DELETEAPPDATA
Var AppStartMenuFolder
Var OldMainBinaryName
Var ExistingVersion
Var PreviousInstallDir
Var AskedDir
Var Compared
Var Answer
Var Dialog
Var FirstChoice
Var SecondChoice
Var RmSession
Var Matches
Var SplitFirst
Var SplitRest
Var OldRest
Var NewRest

Name "${PRODUCTNAME}" "${PRODUCTNAME_AMP}"
BrandingText "${COPYRIGHT}"
OutFile "${OUTFILE}"
ShowInstDetails nevershow
ShowUninstDetails nevershow
; Only for the name in the page for the folder.
!define NO_DIR "none\${PRODUCTNAME}"
InstallDir "${NO_DIR}"

VIProductVersion "${VERSIONWITHBUILD}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "FileDescription" "${PRODUCTNAME}"
VIAddVersionKey "CompanyName" "${MANUFACTURER}"
VIAddVersionKey "LegalCopyright" "${COPYRIGHT}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

!if "${INSTALLMODE}" == "perMachine"
  RequestExecutionLevel admin
!else if "${INSTALLMODE}" == "currentUser"
  RequestExecutionLevel user
!else
  !define MULTIUSER_MUI
  !define MULTIUSER_EXECUTIONLEVEL Highest
  !define MULTIUSER_INSTALLMODE_COMMANDLINE
  !define MULTIUSER_INSTALLMODE_INSTDIR "${PRODUCTNAME}"
  !define MULTIUSER_INSTALLMODE_FUNCTION UseOldFolder
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_KEY "${UNINSTKEY}"
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_VALUENAME "CurrentUser"
  !if "${ARCH}" != "x86"
    !define MULTIUSER_USE_PROGRAMFILES64
  !endif
  !include MultiUser.nsh
!endif

; Pages

!ifdef INSTALLERICON
  !ifndef MUI_ICON
    !define MUI_ICON "${INSTALLERICON}"
  !endif
!endif

!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_WELCOME
!if "${INSTALLMODE}" == "both"
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MULTIUSER_PAGE_INSTALLMODE
!endif
Page custom OldPage OldPageLeave
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES

!define MUI_FINISHPAGE_NOAUTOCLOSE
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(createDesktop)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION DesktopShortcut
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION RunMainBinary
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!ifmacrodef NSIS_HOOK_PREFINISHPAGE
  !insertmacro NSIS_HOOK_PREFINISHPAGE
!endif
!insertmacro MUI_PAGE_FINISH

!define MUI_PAGE_CUSTOMFUNCTION_PRE un.SkipIfPassive
!insertmacro MUI_UNPAGE_CONFIRM
UninstPage custom un.DataPage un.DataPageLeave
!insertmacro MUI_UNPAGE_INSTFILES

!macro TEXTS language
  !insertmacro MUI_LANGUAGE "${language}"
  LangString createDesktop 0 "Create desktop shortcut"
  LangString appRunning 0 " is running. Click OK to close it."
  LangString appNotClosed 0 " is running and could not be closed. Close it, then try again."
  LangString oldTitle 0 "Already installed"
  LangString oldNewer 0 "A newer version is installed: "
  LangString oldOlder 0 "Another version is installed: "
  LangString oldSame 0 "This version is installed already: "
  LangString oldRemove 0 "Uninstall it first"
  LangString oldKeep 0 "Install over it"
  LangString oldOnlyRemove 0 "Uninstall it and close"
  LangString oldFailed 0 "The installed version could not be uninstalled."
  LangString noDowngrade 0 "A newer version is installed, and this installer does not replace it."
  LangString not64 0 "This program needs a 64-bit Windows."
  LangString dataTitle 0 "Data of the program"
  LangString dataText 0 "Delete the settings and data of the program too"
  LangString webviewGet 0 "Installing Microsoft Edge WebView2, which the program needs"
  LangString webviewFailed 0 "Microsoft Edge WebView2 could not be installed, and the program cannot run without it: "
!macroend
!insertmacro EACH_LANGUAGE TEXTS

Function SkipIfPassive
  ${If} $PassiveMode = 1
    Abort
  ${EndIf}
FunctionEnd

Function un.SkipIfPassive
  ${If} $PassiveMode = 1
    Abort
  ${EndIf}
FunctionEnd

; For both the installer and the uninstaller

; Where SHCTX leads, and which half of the registry a 64-bit Windows shows.
!macro SetContext
  !ifdef SHELLCONTEXT
    SetShellVarContext ${SHELLCONTEXT}
  !endif
  SetRegView ${REGISTRYVIEW}
!macroend

!macro READ_FLAG name variable
  ClearErrors
  ${GetOptions} $InstallerArgs "${name}" $Answer
  ${IfNot} ${Errors}
    StrCpy ${variable} 1
  ${EndIf}
  ClearErrors
!macroend

; Tells whoever started a silent installer, if that is a console: the program has none itself.
!macro WriteErrorToConsole message
  System::Call 'kernel32::AttachConsole(i -1)'
  Push $0
  ; To read and write, shared for both, as Windows asks for a console of another program.
  System::Call 'kernel32::CreateFileW(w "CONOUT$$", i 0xC0000000, i 3, p 0, i 3, i 0, p 0) p .r0'
  ${If} $0 <> -1
    FileWrite $0 "${message}$\r$\n"
    FileClose $0
  ${EndIf}
  Pop $0
!macroend

; Closes all processes of a program file. Asks first, but not in the silent and passive mode.
; Changes no register.
!macro CheckIfAppIsRunning path name
  !define /redef CLOSE_ID ${__COUNTER__}
  Push $0
  Push $1
  Push $2
  Push $3
  !insertmacro RestartManager_StartSession $RmSession
  ${If} $RmSession != ""
    !insertmacro RestartManager_RegisterFile $RmSession "${path}"
    ${If} $0 = 0
      ; No room for a list: 234, if there is anything to list.
      System::Call 'RSTRTMGR::RmGetList(i $RmSession, *i .r1, *i 0 r2, p 0, *i .r3) i .r0'
      ${If} $0 = 234
        ${IfNot} ${Silent}
        ${AndIf} $PassiveMode <> 1
          MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "${name}$(appRunning)" /SD IDOK IDOK close_${CLOSE_ID}
          !insertmacro RestartManager_EndSession $RmSession
          Abort
        ${EndIf}
        close_${CLOSE_ID}:
        System::Call 'RSTRTMGR::RmShutdown(i $RmSession, i ${RmForceShutdown}, p 0) i .r0'
        ${If} $0 <> 0
          !insertmacro RestartManager_EndSession $RmSession
          ${If} ${Silent}
            !insertmacro WriteErrorToConsole "${name}$(appNotClosed)"
            SetErrorLevel 2
          ${EndIf}
          Abort "${name}$(appNotClosed)"
        ${EndIf}
      ${EndIf}
    ${EndIf}
    !insertmacro RestartManager_EndSession $RmSession
  ${EndIf}
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

; Shortcuts. `$x->N(..)` calls the method N of an interface, counted from 0 in the order of the
; Windows headers: 0 is QueryInterface and 2 Release for all, 5 and 6 are IPersistFile's Load and
; Save, 3 is IShellLinkW's GetPath, 6 and 7 are IPropertyStore's SetValue and Commit.

Var Link      ; IShellLinkW
Var LinkFile  ; IPersistFile of the same
Var LinkPath

; Reads the shortcut $LinkPath to use it as ${mode}: $0 is 0 (S_OK) if that went well. The caller
; saves the registers, and CLOSE_LINK follows in every case.
!macro OPEN_LINK mode
  StrCpy $Link 0
  StrCpy $LinkFile 0
  StrCpy $0 1
  ${If} ${FileExists} $LinkPath
    System::Call 'ole32::CoCreateInstance(g "{00021401-0000-0000-C000-000000000046}", p 0, i 1, g "{000214F9-0000-0000-C000-000000000046}", *p 0 r1) i .r0'
    ${If} $0 = 0
      StrCpy $Link $1
      System::Call '$Link->0(g "{0000010B-0000-0000-C000-000000000046}", *p 0 r1) i .r0'
      ${If} $0 = 0
        StrCpy $LinkFile $1
        System::Call '$LinkFile->5(w "$LinkPath", i ${mode}) i .r0'
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro CLOSE_LINK
  ${If} $LinkFile <> 0
    System::Call '$LinkFile->2()'
  ${EndIf}
  ${If} $Link <> 0
    System::Call '$Link->2()'
  ${EndIf}
!macroend

; Pushes 1 if the shortcut leads to the file, else 0.
!macro IsShortcutTarget shortcut target
  StrCpy $LinkPath "${shortcut}"
  StrCpy $Matches "${target}"
  System::Store S
  !insertmacro OPEN_LINK 0 ; STGM_READ
  StrCpy $1 ""
  ${If} $0 = 0
    System::Call '$Link->3(w .r1, i 1024, p 0, i 4) i .r0' ; SLGP_RAWPATH
  ${EndIf}
  !insertmacro CLOSE_LINK
  ${If} $0 = 0
  ${AndIf} $1 != ""
  ${AndIf} $1 == $Matches
    StrCpy $Matches 1
  ${Else}
    StrCpy $Matches 0
  ${EndIf}
  System::Store L
  Push $Matches
!macroend

; Gives the shortcut the identifier of the program, by which Windows groups windows and shows
; notifications: the property System.AppUserModel.ID, a text (VT_LPWSTR, 31). The shortcut is
; written only if all went well, else it stays as it is.
!macro SetLnkAppUserModelId shortcut
  StrCpy $LinkPath "${shortcut}"
  System::Store S
  !insertmacro OPEN_LINK 2 ; STGM_READWRITE
  StrCpy $1 0
  ${If} $0 = 0
    System::Call '$Link->0(g "{886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99}", *p 0 r1) i .r0' ; IPropertyStore
    ${If} $0 <> 0
      StrCpy $1 0
    ${EndIf}
  ${EndIf}
  ${If} $1 <> 0
    System::Call 'shlwapi::SHStrDupW(w "${BUNDLEID}", *p 0 r2) i .r0'
    ${If} $0 = 0
      System::Call '*(&g16 "{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}", i 5) p .r3'
      System::Call '*(&i2 31, &i6 0, p r2, p 0) p .r4'
      ${If} $3 <> 0
      ${AndIf} $4 <> 0
        System::Call '$1->6(p r3, p r4) i .r0'
        ${If} $0 = 0
          System::Call '$1->7() i .r0'
        ${EndIf}
        ${If} $0 = 0
          System::Call '$LinkFile->6(w "$LinkPath", i 1) i .r0'
        ${EndIf}
      ${EndIf}
      System::Free $4
      System::Free $3
      System::Call 'ole32::CoTaskMemFree(p r2)'
    ${EndIf}
    System::Call '$1->2()'
  ${EndIf}
  !insertmacro CLOSE_LINK
  System::Store L
!macroend

; What the registry says is not trusted: with a pattern or the name of another folder, more would
; be deleted than the program.

; Empties ${variable} if it has the letter.
!macro REFUSE variable letter
  StrCpy $SplitRest "x${variable}"
  !insertmacro SPLIT "${letter}"
  ${If} $SplitFirst != "x${variable}"
    StrCpy ${variable} ""
  ${EndIf}
!macroend

; $SplitRest in two at the first ${at}: $SplitFirst is what is before it, $SplitRest what is after.
!macro SPLIT at
  Push $0
  Push $1
  StrCpy $0 0
  ${Do}
    StrCpy $1 $SplitRest 1 $0
    ${If} $1 == "${at}"
    ${OrIf} $1 == ""
      ${Break}
    ${EndIf}
    IntOp $0 $0 + 1
  ${Loop}
  StrCpy $SplitFirst $SplitRest $0
  IntOp $0 $0 + 1
  StrCpy $SplitRest $SplitRest "" $0
  Pop $1
  Pop $0
!macroend

; Start

Function .onInit
  ${GetParameters} $InstallerArgs
  !insertmacro READ_FLAG "/P" $PassiveMode
  !insertmacro READ_FLAG "/NS" $NoShortcutMode
  !insertmacro READ_FLAG "/UPDATE" $UpdateMode
  !insertmacro SetContext
  !if "${ARCH}" != "x86"
    ${IfNot} ${RunningX64}
    ${AndIfNot} ${IsNativeARM64}
      MessageBox MB_ICONSTOP "$(not64)" /SD IDOK
      SetErrorLevel 2
      Quit
    ${EndIf}
  !endif

  StrCpy $AskedDir ""
  ${If} $INSTDIR != "${NO_DIR}"
    StrCpy $AskedDir $INSTDIR ; /D=
  ${EndIf}
  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_INIT
  !else
    !if "${INSTALLMODE}" == "currentUser"
      StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
    !else if "${ARCH}" == "x86"
      StrCpy $INSTDIR "$PROGRAMFILES32\${PRODUCTNAME}"
    !else
      StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
    !endif
    Call UseOldFolder
  !endif

  !if "${ALLOWDOWNGRADES}" == "false"
    ${If} ${Silent}
    ${OrIf} $PassiveMode = 1
    ${OrIf} $UpdateMode = 1
      Call CompareWithOld
      ${If} $Compared = -1
        ${If} ${Silent}
          !insertmacro WriteErrorToConsole "$(noDowngrade)"
        ${Else}
          MessageBox MB_ICONSTOP "$(noDowngrade)"
        ${EndIf}
        SetErrorLevel 2
        Quit
      ${EndIf}
    ${EndIf}
  !endif
FunctionEnd

; The folder of the installed version, so that the new one replaces it: /D= goes first.
Function UseOldFolder
  Call FindOld
  ${If} $AskedDir != ""
    StrCpy $INSTDIR $AskedDir
  ${ElseIf} $PreviousInstallDir != ""
    StrCpy $INSTDIR $PreviousInstallDir
  ${EndIf}
FunctionEnd

Function FindOld
  Push $0
  StrCpy $PreviousInstallDir ""
  ReadRegStr $0 SHCTX "${UNINSTKEY}" "UninstallString"
  ${If} $0 != ""
    StrCpy $Answer $0 1
    ${If} $Answer == '"'
      StrCpy $0 $0 -1 1
    ${EndIf}
    ${GetParent} $0 $PreviousInstallDir
  ${EndIf}
  ${If} $PreviousInstallDir == ""
    ReadRegStr $PreviousInstallDir SHCTX "${MANUPRODUCTKEY}" ""
  ${EndIf}
  !insertmacro REFUSE $PreviousInstallDir "*"
  !insertmacro REFUSE $PreviousInstallDir "?"
  !insertmacro REFUSE $PreviousInstallDir "/"
  StrCpy $0 $PreviousInstallDir 2
  ${If} $0 != "\\"
    StrCpy $0 $0 1 1
    ${If} $0 != ":"
      StrCpy $PreviousInstallDir ""
    ${EndIf}
  ${EndIf}
  ReadRegStr $ExistingVersion SHCTX "${UNINSTKEY}" "DisplayVersion"
  Pop $0
FunctionEnd

; Versions, as https://semver.org orders them

; $Compared: 1 if this version is newer than the installed one, 0 if it is the same, else -1.
Function CompareWithOld
  Push $0
  Push $1
  StrCpy $Compared 1
  ${If} $ExistingVersion != ""
    StrCpy $SplitRest "${VERSION}"
    !insertmacro SPLIT "+"
    StrCpy $SplitRest $SplitFirst
    !insertmacro SPLIT "-"
    StrCpy $0 $SplitFirst
    StrCpy $NewRest $SplitRest
    StrCpy $SplitRest $ExistingVersion
    !insertmacro SPLIT "+"
    StrCpy $SplitRest $SplitFirst
    !insertmacro SPLIT "-"
    StrCpy $1 $SplitFirst
    StrCpy $OldRest $SplitRest
    ${VersionCompare} $0 $1 $Compared
    ${If} $Compared = 2
      StrCpy $Compared -1
    ${ElseIf} $Compared = 0
      Call ComparePreRelease
    ${EndIf}
  ${EndIf}
  Pop $1
  Pop $0
FunctionEnd

; $Compared for what is behind the `-`. Nothing there is the release, which is newer.
Function ComparePreRelease
  ${If} $NewRest == $OldRest
    StrCpy $Compared 0
    Return
  ${ElseIf} $NewRest == ""
    StrCpy $Compared 1
    Return
  ${ElseIf} $OldRest == ""
    StrCpy $Compared -1
    Return
  ${EndIf}
  Push $0
  Push $1
  Push $2
  Push $3
  ${Do}
    StrCpy $SplitRest $NewRest
    !insertmacro SPLIT "."
    StrCpy $0 $SplitFirst
    StrCpy $NewRest $SplitRest
    StrCpy $SplitRest $OldRest
    !insertmacro SPLIT "."
    StrCpy $1 $SplitFirst
    StrCpy $OldRest $SplitRest
    ; The one with more parts is newer.
    ${If} $1 == ""
      StrCpy $Compared 1
      ${Break}
    ${EndIf}
    ${If} $0 == ""
      StrCpy $Compared -1
      ${Break}
    ${EndIf}
    ${If} $0 != $1
      StrCpy $SplitFirst $0
      Call IsNumber
      StrCpy $2 $SplitFirst
      StrCpy $SplitFirst $1
      Call IsNumber
      StrCpy $3 $SplitFirst
      StrCpy $Compared -1
      ${If} $2 <> $3
        ; A number is older than a word.
        ${If} $3 = 1
          StrCpy $Compared 1
        ${EndIf}
      ${ElseIf} $2 = 1
        ${If} $0 > $1
          StrCpy $Compared 1
        ${EndIf}
      ${ElseIf} $0 S> $1
        StrCpy $Compared 1
      ${EndIf}
      ${Break}
    ${EndIf}
  ${Loop}
  Pop $3
  Pop $2
  Pop $1
  Pop $0
FunctionEnd

; Makes $SplitFirst 1 if it has digits only, else 0.
Function IsNumber
  Push $0
  Push $1
  StrCpy $1 1
  ${DoUntil} $SplitFirst == ""
    StrCpy $0 $SplitFirst 1
    StrCpy $SplitFirst $SplitFirst "" 1
    ; Text that is no number is 0.
    ${If} $0 != "0"
      IntOp $0 $0 + 0
      ${If} $0 = 0
        StrCpy $1 0
      ${EndIf}
    ${EndIf}
  ${Loop}
  StrCpy $SplitFirst $1
  Pop $1
  Pop $0
FunctionEnd

; The page about an installed version

Function OldPage
  ${If} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    Abort
  ${EndIf}
  Call FindOld
  ReadRegStr $Answer SHCTX "${UNINSTKEY}" "UninstallString"
  ${If} $Answer == ""
  ${OrIf} $PreviousInstallDir == ""
    Abort
  ${EndIf}
  Call CompareWithOld
  !insertmacro MUI_HEADER_TEXT "$(oldTitle)" "$ExistingVersion"
  nsDialogs::Create 1018
  Pop $Dialog
  ${If} $Compared = 0
    StrCpy $Answer "$(oldSame)$ExistingVersion"
  ${ElseIf} $Compared = 1
    StrCpy $Answer "$(oldOlder)$ExistingVersion"
  ${Else}
    StrCpy $Answer "$(oldNewer)$ExistingVersion"
  ${EndIf}
  ${NSD_CreateLabel} 0 0 100% 24u $Answer
  Pop $Answer
  ${If} $Compared = 0
    ${NSD_CreateRadioButton} 20u 40u -20u 12u "$(oldKeep)"
    Pop $FirstChoice
    ${NSD_CreateRadioButton} 20u 58u -20u 12u "$(oldOnlyRemove)"
    Pop $SecondChoice
  ${Else}
    ${NSD_CreateRadioButton} 20u 40u -20u 12u "$(oldRemove)"
    Pop $FirstChoice
    ${NSD_CreateRadioButton} 20u 58u -20u 12u "$(oldKeep)"
    Pop $SecondChoice
    !if "${ALLOWDOWNGRADES}" == "false"
      ${If} $Compared = -1
        EnableWindow $SecondChoice 0
      ${EndIf}
    !endif
  ${EndIf}
  ${NSD_Check} $FirstChoice
  nsDialogs::Show
FunctionEnd

Function OldPageLeave
  ${NSD_GetState} $FirstChoice $Answer
  ${If} $Compared = 0
    ${If} $Answer = ${BST_CHECKED}
      Return
    ${EndIf}
  ${ElseIf} $Answer <> ${BST_CHECKED}
    Return
  ${EndIf}
  ; `_?=` makes the uninstaller run where it is, so that this waits for its end.
  ReadRegStr $Answer SHCTX "${UNINSTKEY}" "UninstallString"
  HideWindow
  ClearErrors
  ExecWait '$Answer _?=$PreviousInstallDir' $Answer
  ${If} ${Errors}
    StrCpy $Answer 2
  ${EndIf}
  BringToFront
  ${If} $Answer <> 0
    ${If} $Answer <> 1 ; the user stopped it
      MessageBox MB_ICONEXCLAMATION "$(oldFailed)"
    ${EndIf}
    Abort
  ${EndIf}
  ${If} $PreviousInstallDir != ""
    Delete "$PreviousInstallDir\uninstall.exe"
    RMDir "$PreviousInstallDir"
  ${EndIf}
  ${If} $Compared = 0
    Quit
  ${EndIf}
FunctionEnd

; Installing

!define WEBVIEW2KEY "Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

!if "${INSTALLWEBVIEW2MODE}" != "skip"
  Var WebView2Version
!endif

Section WebView2
  !if "${INSTALLWEBVIEW2MODE}" != "skip"
    ; Microsoft names these places; EdgeUpdate is a 32-bit program.
    SetRegView 32
    ReadRegStr $WebView2Version HKLM "Software\${WEBVIEW2KEY}" "pv"
    ${If} $WebView2Version == ""
      ReadRegStr $WebView2Version HKCU "Software\${WEBVIEW2KEY}" "pv"
    ${EndIf}
    !insertmacro SetContext
    ${If} $WebView2Version == "0.0.0.0"
      StrCpy $WebView2Version ""
    ${EndIf}
    StrCpy $Answer 0
    ${If} $WebView2Version == ""
      ${If} $UpdateMode <> 1
        StrCpy $Answer 1
      ${EndIf}
    ${Else}
      !ifdef MINIMUMWEBVIEW2VERSION
        ${VersionCompare} "${MINIMUMWEBVIEW2VERSION}" $WebView2Version $Answer
      !endif
    ${EndIf}
    ${If} $Answer = 1
      DetailPrint "$(webviewGet)"
      InitPluginsDir
      !if "${INSTALLWEBVIEW2MODE}" == "embed"
        File "/oname=$PLUGINSDIR\webview2.exe" "${WEBVIEW2INSTALLERPATH}"
      !else
        ; Not with NSISdl, which has no TLS.
        System::Call 'urlmon::URLDownloadToFileW(p 0, w "https://go.microsoft.com/fwlink/p/?LinkId=2124703", w "$PLUGINSDIR\webview2.exe", i 0, p 0) i .s'
        Pop $Answer
        ${If} $Answer != 0
          ${If} $WebView2Version == ""
            Abort "$(webviewFailed)$Answer"
          ${EndIf}
        ${EndIf}
      !endif
      ; An old one still runs most programs, so an update of it may fail.
      ClearErrors
      ExecWait '"$PLUGINSDIR\webview2.exe" /silent /install' $Answer
      ${If} ${Errors}
      ${OrIf} $Answer <> 0
        ${If} $WebView2Version == ""
          Abort "$(webviewFailed)$Answer"
        ${EndIf}
      ${EndIf}
    ${EndIf}
  !endif
SectionEnd

Section Install
  SetOutPath $INSTDIR
  !ifmacrodef NSIS_HOOK_PREINSTALL
    !insertmacro NSIS_HOOK_PREINSTALL
  !endif
  SetOutPath $INSTDIR
  ReadRegStr $OldMainBinaryName SHCTX "${UNINSTKEY}" "MainBinaryName"
  !insertmacro REFUSE $OldMainBinaryName "*"
  !insertmacro REFUSE $OldMainBinaryName "?"
  !insertmacro REFUSE $OldMainBinaryName "/"
  !insertmacro REFUSE $OldMainBinaryName "\"
  !insertmacro REFUSE $OldMainBinaryName ":"
  !insertmacro CLOSE_PROGRAMS
  ${If} $OldMainBinaryName != ""
  ${AndIf} $OldMainBinaryName != "${MAINBINARYNAME}.exe"
    !insertmacro CheckIfAppIsRunning "$INSTDIR\$OldMainBinaryName" "${PRODUCTNAME}"
    Delete "$INSTDIR\$OldMainBinaryName"
  ${EndIf}
  !insertmacro INSTALL_FILES

  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR
  !if "${INSTALLMODE}" == "both"
    WriteRegStr SHCTX "${UNINSTKEY}" $MultiUser.InstallMode 1
  !endif
  WriteRegStr SHCTX "${UNINSTKEY}" "MainBinaryName" "${MAINBINARYNAME}.exe"
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayIcon" '"$INSTDIR\${MAINBINARYNAME}.exe"'
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr SHCTX "${UNINSTKEY}" "InstallLocation" '"$INSTDIR"'
  WriteRegStr SHCTX "${UNINSTKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr SHCTX "${UNINSTKEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoRepair" 1
  WriteRegDWORD SHCTX "${UNINSTKEY}" "EstimatedSize" ${ESTIMATEDSIZE}
  !ifdef HOMEPAGE
    WriteRegStr SHCTX "${UNINSTKEY}" "URLInfoAbout" "${HOMEPAGE}"
    WriteRegStr SHCTX "${UNINSTKEY}" "URLUpdateInfo" "${HOMEPAGE}"
    WriteRegStr SHCTX "${UNINSTKEY}" "HelpLink" "${HOMEPAGE}"
  !endif

  Call StartMenuShortcut
  ; There is no last page that asks for it.
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    Call DesktopShortcut
  ${EndIf}

  !ifmacrodef NSIS_HOOK_POSTINSTALL
    !insertmacro NSIS_HOOK_POSTINSTALL
  !endif
  ${If} $PassiveMode = 1
    SetAutoClose true
  ${EndIf}
SectionEnd

; Makes a shortcut. An update makes none, as the user may have removed it, but one to the old
; name of the program gets the new one.
!macro SHORTCUT folder
  StrCpy $Answer 1
  ${If} $UpdateMode = 1
  ${OrIf} $NoShortcutMode = 1
    StrCpy $Answer 0
    ${If} $OldMainBinaryName != ""
      !insertmacro IsShortcutTarget "${folder}\${PRODUCTNAME}.lnk" "$INSTDIR\$OldMainBinaryName"
      Pop $Answer
    ${EndIf}
  ${EndIf}
  ${If} $Answer = 1
    CreateDirectory "${folder}"
    SetOutPath $INSTDIR ; where the program starts
    CreateShortcut "${folder}\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    !insertmacro SetLnkAppUserModelId "${folder}\${PRODUCTNAME}.lnk"
  ${EndIf}
!macroend

Function StartMenuShortcut
  StrCpy $AppStartMenuFolder "${STARTMENUFOLDER}"
  !if "${STARTMENUFOLDER}" == ""
    !insertmacro SHORTCUT "$SMPROGRAMS"
  !else
    !insertmacro SHORTCUT "$SMPROGRAMS\${STARTMENUFOLDER}"
  !endif
FunctionEnd

Function DesktopShortcut
  !insertmacro SHORTCUT "$DESKTOP"
FunctionEnd

; Starts the program as the user, also from an installer that runs as an administrator: the
; Explorer starts it then. It takes no arguments, but a shortcut has them.
Function RunMainBinary
  StrCpy $Answer ""
  Call StartProgram
FunctionEnd

; With the arguments in $Answer
Function StartProgram
  Push $0
  UserInfo::GetAccountType
  Pop $0
  SetOutPath $INSTDIR
  ${If} $0 != "Admin"
    Exec '"$INSTDIR\${MAINBINARYNAME}.exe" $Answer'
  ${ElseIf} $Answer == ""
    Exec '"$WINDIR\explorer.exe" "$INSTDIR\${MAINBINARYNAME}.exe"'
  ${Else}
    CreateShortcut "$INSTDIR\start.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" $Answer
    ExecWait '"$WINDIR\explorer.exe" "$INSTDIR\start.lnk"'
    Sleep 2000
    Delete "$INSTDIR\start.lnk"
  ${EndIf}
  Pop $0
FunctionEnd

Function .onInstSuccess
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    StrCpy $Dialog 0
    ${GetParameters} $InstallerArgs
    !insertmacro READ_FLAG "/R" $Dialog
    ${If} $Dialog = 1
      StrCpy $Answer ""
      ${GetOptions} $InstallerArgs "/ARGS" $Answer
      Call StartProgram
    ${EndIf}
  ${EndIf}
FunctionEnd

; Uninstalling

Function un.onInit
  !insertmacro SetContext
  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_UNINIT
  !endif
  !insertmacro MUI_UNGETLANGUAGE
  ${GetParameters} $InstallerArgs
  !insertmacro READ_FLAG "/P" $PassiveMode
  !insertmacro READ_FLAG "/UPDATE" $UpdateMode
  !insertmacro READ_FLAG "/DELETEAPPDATA" $DeleteAppDataCheckboxState
FunctionEnd

Function un.DataPage
  ${If} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    Abort
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "$(dataTitle)" ""
  nsDialogs::Create 1018
  Pop $Dialog
  ${NSD_CreateCheckbox} 0 10u 100% 12u "$(dataText)"
  Pop $FirstChoice
  ${If} $DeleteAppDataCheckboxState = 1
    ${NSD_Check} $FirstChoice
  ${EndIf}
  nsDialogs::Show
FunctionEnd

Function un.DataPageLeave
  ${NSD_GetState} $FirstChoice $DeleteAppDataCheckboxState
FunctionEnd

!macro DELETE_SHORTCUT folder
  !insertmacro IsShortcutTarget "${folder}\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  Pop $Answer
  ${If} $Answer = 1
    Delete "${folder}\${PRODUCTNAME}.lnk"
  ${EndIf}
!macroend

Section Uninstall
  !ifmacrodef NSIS_HOOK_PREUNINSTALL
    !insertmacro NSIS_HOOK_PREUNINSTALL
  !endif
  !insertmacro CLOSE_PROGRAMS

  ${If} $UpdateMode <> 1
    !insertmacro DELETE_SHORTCUT "$SMPROGRAMS"
    !insertmacro DELETE_SHORTCUT "$DESKTOP"
    !if "${STARTMENUFOLDER}" != ""
      StrCpy $AppStartMenuFolder "${STARTMENUFOLDER}"
      !insertmacro DELETE_SHORTCUT "$SMPROGRAMS\${STARTMENUFOLDER}"
      RMDir "$SMPROGRAMS\${STARTMENUFOLDER}"
    !endif
  ${EndIf}

  !insertmacro DELETE_FILES
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  DeleteRegKey SHCTX "${UNINSTKEY}"
  ${If} $UpdateMode <> 1
    ; Where a program registers itself to start with Windows
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
    ${If} $DeleteAppDataCheckboxState = 1
      DeleteRegKey SHCTX "${MANUPRODUCTKEY}"
      DeleteRegKey /ifempty SHCTX "${MANUKEY}"
      SetShellVarContext current
      RMDir /r "$APPDATA\${BUNDLEID}"
      RMDir /r "$LOCALAPPDATA\${BUNDLEID}"
      !insertmacro SetContext
    ${EndIf}
  ${EndIf}

  !ifmacrodef NSIS_HOOK_POSTUNINSTALL
    !insertmacro NSIS_HOOK_POSTUNINSTALL
  !endif
  ${If} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    SetAutoClose true
  ${EndIf}
SectionEnd
