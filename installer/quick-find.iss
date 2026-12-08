; Inno Setup script for the Quick Find Windows installer.
; The release workflow passes /DAppVersion=x.y.z.
; Build locally (after `cargo build --release`) with:
;   iscc /DAppVersion=1.0.0 installer\quick-find.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{4E8A7C2F-91B3-4D6A-A8E5-3C1D7F2B9A04}
AppName=Quick Find
AppVersion={#AppVersion}
AppVerName=Quick Find {#AppVersion}
AppPublisher=TimWJT
AppPublisherURL=https://github.com/TimWJT/quick-find
AppSupportURL=https://github.com/TimWJT/quick-find/issues
VersionInfoProductName=Quick Find
VersionInfoVersion={#AppVersion}.0
; Installs the LocalSystem service + binaries to C:\Program Files\QuickFind.
DefaultDirName={autopf}\QuickFind
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=admin
ChangesEnvironment=yes
OutputDir=..\dist
OutputBaseFilename=QuickFind-{#AppVersion}-setup
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\quickfind.exe
UninstallDisplayName=Quick Find
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Tasks]
Name: "addpath"; Description: "Add qf.exe to system PATH (search from any terminal)"

[Files]
Source: "..\target\release\quickfind-service.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\qf.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\quickfind.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
; Straight in the Start menu (no folder), so searching "quick find" finds it.
Name: "{autoprograms}\Quick Find"; Filename: "{app}\quickfind.exe"

[Run]
; Registers (or updates) and starts the QuickFind LocalSystem service.
Filename: "{app}\quickfind-service.exe"; Parameters: "--install"; Flags: runhidden waituntilterminated
; Launch the unelevated search window as the signed-in user.
Filename: "{app}\quickfind.exe"; Description: "Open Quick Find now"; Flags: nowait postinstall skipifsilent runasoriginaluser
; An in-app silent update relaunches Quick Find in the tray as the signed-in user.
Filename: "{app}\quickfind.exe"; Parameters: "--tray"; Flags: nowait runasoriginaluser; Check: WizardSilent

[UninstallRun]
Filename: "{app}\quickfind.exe"; Parameters: "--quit"; Flags: runhidden waituntilterminated; RunOnceId: "QuitQuickFind"
Filename: "{app}\quickfind-service.exe"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "UninstallQuickFindService"

[UninstallDelete]
Type: files; Name: "{app}\*.old"

[Code]
const
  WindowMutex = 'Local\QuickFind.Window';
  EnvKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';

procedure StopRunningAppAndService;
var
  Dir: String;
  Code, Waited: Integer;
begin
  Dir := ExpandConstant('{autopf}\QuickFind');
  if RegQueryStringValue(HKLM, ExpandConstant('Software\Microsoft\Windows\CurrentVersion\Uninstall\{#SetupSetting("AppId")}_is1'), 'InstallLocation', Dir) then
    Dir := RemoveBackslashUnlessRoot(Dir);

  if FileExists(AddBackslash(Dir) + 'quickfind.exe') then
    Exec(AddBackslash(Dir) + 'quickfind.exe', '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);

  Waited := 0;
  while CheckForMutexes(WindowMutex) and (Waited < 10000) do
  begin
    Sleep(250);
    Waited := Waited + 250;
  end;

  // Stop the Windows service if it is running so quickfind-service.exe can be overwritten.
  Exec(ExpandConstant('{sys}\net.exe'), 'stop QuickFind', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

// Runs right before files are copied (not before the wizard starts, so cancelling leaves
// any running Quick Find untouched).
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRunningAppAndService;
  Result := '';
end;

function InitializeUninstall: Boolean;
var
  Code, Waited: Integer;
  AppExe: String;
begin
  Result := True;
  AppExe := ExpandConstant('{app}\quickfind.exe');
  if FileExists(AppExe) then
    Exec(AppExe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Waited := 0;
  while CheckForMutexes(WindowMutex) and (Waited < 10000) do
  begin
    Sleep(250);
    Waited := Waited + 250;
  end;
end;

procedure EnvAddPath(Path: String);
var
  Paths: String;
begin
  if not RegQueryStringValue(HKLM, EnvKey, 'Path', Paths) then
    Paths := '';
  if Pos(';' + Uppercase(Path) + ';', ';' + Uppercase(Paths) + ';') > 0 then
    Exit;
  if (Paths <> '') and (Paths[Length(Paths)] <> ';') then
    Paths := Paths + ';';
  Paths := Paths + Path;
  RegWriteExpandStringValue(HKLM, EnvKey, 'Path', Paths);
end;

procedure EnvRemovePath(Path: String);
var
  Paths, UpperPaths, UpperTarget: String;
  P: Integer;
begin
  if not RegQueryStringValue(HKLM, EnvKey, 'Path', Paths) then
    Exit;
  UpperPaths := ';' + Uppercase(Paths) + ';';
  UpperTarget := ';' + Uppercase(Path) + ';';
  P := Pos(UpperTarget, UpperPaths);
  if P = 0 then
    Exit;
  Delete(Paths, P, Length(Path));
  StringChangeEx(Paths, ';;', ';', True);
  if (Paths <> '') and (Paths[1] = ';') then
    Delete(Paths, 1, 1);
  if (Paths <> '') and (Paths[Length(Paths)] = ';') then
    Delete(Paths, Length(Paths), 1);
  RegWriteExpandStringValue(HKLM, EnvKey, 'Path', Paths);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addpath') then
    EnvAddPath(ExpandConstant('{app}'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    EnvRemovePath(ExpandConstant('{app}'));
    RegDeleteValue(HKCU, RunKey, 'QuickFind');
  end;
end;
