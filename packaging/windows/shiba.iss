; The Windows installer (Inno Setup 6). scripts/package-windows.ps1 runs it.
; It installs for the current user, so it needs no administrator, and appears in
; Settings > Apps, where it can be uninstalled.
[Setup]
AppId={{0E0B7C55-6C0F-4B1D-9B53-3B0B6D1B7E52}
AppName=shibalang
AppVersion={#Version}
AppPublisher=Jim Yu
AppPublisherURL=https://github.com/pafera/shibalang
DefaultDirName={autopf}\shibalang
DisableProgramGroupPage=yes
DisableDirPage=no
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
LicenseFile={#Home}\LICENSE
UninstallDisplayName=shibalang {#Version}
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
ChangesEnvironment=yes
CloseApplications=yes

[Tasks]
Name: path; Description: "Add shibac to PATH"
Name: llvm; Description: "Install LLVM's clang, which shibac links with"; GroupDescription: "Missing tools (from Microsoft's winget):"; Check: NeedsClang
Name: vctools; Description: "Install the Visual Studio 2022 Build Tools (several GB)"; GroupDescription: "Missing tools (from Microsoft's winget):"; Check: NeedsVcTools

[InstallDelete]
; The last version's files, which this one may not have.
Type: filesandordirs; Name: "{app}\std"
Type: filesandordirs; Name: "{app}\registry"

[Files]
Source: "{#Home}\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion

[Run]
Filename: "winget"; Parameters: "install --id LLVM.LLVM -e --accept-package-agreements --accept-source-agreements"; StatusMsg: "Installing LLVM..."; Tasks: llvm
Filename: "winget"; Parameters: "install --id Microsoft.VisualStudio.2022.BuildTools -e --accept-package-agreements --accept-source-agreements --override ""--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"""; StatusMsg: "Installing the Visual Studio Build Tools..."; Tasks: vctools

[Code]
function NeedsClang: Boolean;
begin
  Result := not WizardSilent and (FileSearch('clang.exe', GetEnv('PATH')) = '') and
    not FileExists(ExpandConstant('{commonpf64}\LLVM\bin\clang.exe'));
end;

function NeedsVcTools: Boolean;
var
  Code: Integer;
  Where, Found: String;
  Lines: AnsiString;
begin
  Found := '';
  Where := ExpandConstant('{commonpf32}\Microsoft Visual Studio\Installer\vswhere.exe');
  if FileExists(Where) and Exec(ExpandConstant('{cmd}'),
    '/c ""' + Where + '" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath > "' +
    ExpandConstant('{tmp}\vs.txt') + '""', '', SW_HIDE, ewWaitUntilTerminated, Code) and
    LoadStringFromFile(ExpandConstant('{tmp}\vs.txt'), Lines) then
    Found := Trim(String(Lines));
  Result := not WizardSilent and (Found = '');
end;

function PathRoot: Integer;
begin
  if IsAdminInstallMode then Result := HKEY_LOCAL_MACHINE else Result := HKEY_CURRENT_USER;
end;

function PathKey: String;
begin
  if IsAdminInstallMode then
    Result := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
  else
    Result := 'Environment';
end;

// PATH without our folder; other entries keep their order and spelling.
function PathWithout(Value, Dir: String): String;
var
  At: Integer;
  Part: String;
begin
  Result := '';
  while Value <> '' do begin
    At := Pos(';', Value);
    if At = 0 then At := Length(Value) + 1;
    Part := Copy(Value, 1, At - 1);
    Delete(Value, 1, At);
    if (Part <> '') and (CompareText(RemoveBackslash(Part), Dir) <> 0) then begin
      if Result <> '' then Result := Result + ';';
      Result := Result + Part;
    end;
  end;
end;

procedure SetPath(Add: Boolean);
var
  Old, New: String;
begin
  if not RegQueryStringValue(PathRoot, PathKey, 'Path', Old) then begin
    // Unreadable is not empty: never write over a PATH that is there.
    if RegValueExists(PathRoot, PathKey, 'Path') then exit;
    Old := '';
  end;
  New := PathWithout(Old, ExpandConstant('{app}'));
  if Add then begin
    if New <> '' then New := New + ';';
    New := New + ExpandConstant('{app}');
  end;
  if New <> Old then
    RegWriteExpandStringValue(PathRoot, PathKey, 'Path', New);
end;

// The background compiler holds shibac.exe open.
procedure StopDaemon;
var
  Code: Integer;
begin
  if FileExists(ExpandConstant('{app}\shibac.exe')) then
    Exec(ExpandConstant('{app}\shibac.exe'), 'daemon stop', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopDaemon;
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('path') then SetPath(True);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then StopDaemon;
  if CurUninstallStep = usPostUninstall then SetPath(False);
end;
