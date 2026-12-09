; Inno Setup script for the Quick Search Windows installer.
; The release workflow passes /DAppVersion=x.y.z.
; Build locally (after `cargo build --release`) with:
;   iscc /DAppVersion=1.0.0 installer\quick-search.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{4FA3F942-E622-4256-9CE0-DF766AA4B3DE}
AppName=Quick Search
AppVersion={#AppVersion}
AppVerName=Quick Search {#AppVersion}
AppPublisher=TimWJT
AppPublisherURL=https://github.com/TimWJT/quick-search
AppSupportURL=https://github.com/TimWJT/quick-search/issues
VersionInfoProductName=Quick Search
VersionInfoVersion={#AppVersion}.0
; Installs the LocalSystem service + binaries to C:\Program Files\QuickSearch.
DefaultDirName={autopf}\QuickSearch
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=admin
ChangesEnvironment=yes
OutputDir=..\dist
OutputBaseFilename=QuickSearch-{#AppVersion}-setup
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\quicksearch.exe
UninstallDisplayName=Quick Search
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Tasks]
Name: "addpath"; Description: "Add qs.exe to system PATH (search from any terminal)"

[Files]
Source: "..\target\release\quicksearch-service.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\qs.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\quicksearch.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
; Straight in the Start menu (no folder), so searching "quick search" finds it.
Name: "{autoprograms}\Quick Search"; Filename: "{app}\quicksearch.exe"

[Run]
; Registers (or updates) and starts the QuickSearch LocalSystem service.
Filename: "{app}\quicksearch-service.exe"; Parameters: "--install"; Flags: runhidden waituntilterminated
; Launch the unelevated search window as the signed-in user.
Filename: "{app}\quicksearch.exe"; Description: "Open Quick Search now"; Flags: nowait postinstall skipifsilent runasoriginaluser
; An in-app silent update relaunches Quick Search in the tray as the signed-in user.
Filename: "{app}\quicksearch.exe"; Parameters: "--tray"; Flags: nowait runasoriginaluser; Check: WizardSilent

[UninstallRun]
Filename: "{app}\quicksearch.exe"; Parameters: "--quit"; Flags: runhidden waituntilterminated; RunOnceId: "QuitQuickSearch"
Filename: "{app}\quicksearch-service.exe"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "UninstallQuickSearchService"

[UninstallDelete]
; Clean uninstall: nothing of Quick Search is left behind. Updates run the installer, not
; this, so they keep the user's data.
Type: files; Name: "{app}\*.old"
Type: dirifempty; Name: "{app}"
; The window's per-user data: recently opened files and pins, window settings, log.
Type: filesandordirs; Name: "{localappdata}\QuickSearch"
; Downloaded updates waiting in Temp.
Type: filesandordirs; Name: "{%TEMP}\QuickSearch-update"
; The service's saved index and log (quicksearch-service --uninstall removes it too).
Type: filesandordirs; Name: "{commonappdata}\QuickSearch"

[Code]
const
  WindowMutex = 'Local\QuickSearch.Window';
  EnvKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';

procedure StopRunningAppAndService;
var
  Dir: String;
  Code, Waited: Integer;
begin
  Dir := ExpandConstant('{autopf}\QuickSearch');
  if RegQueryStringValue(HKLM, ExpandConstant('Software\Microsoft\Windows\CurrentVersion\Uninstall\{#SetupSetting("AppId")}_is1'), 'InstallLocation', Dir) then
    Dir := RemoveBackslashUnlessRoot(Dir);

  if FileExists(AddBackslash(Dir) + 'quicksearch.exe') then
    Exec(AddBackslash(Dir) + 'quicksearch.exe', '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);

  Waited := 0;
  while CheckForMutexes(WindowMutex) and (Waited < 10000) do
  begin
    Sleep(250);
    Waited := Waited + 250;
  end;

  // Stop the Windows service if it is running so quicksearch-service.exe can be overwritten.
  Exec(ExpandConstant('{sys}\net.exe'), 'stop QuickSearch', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

// Runs right before files are copied (not before the wizard starts, so cancelling leaves
// any running Quick Search untouched).
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRunningAppAndService;
  Result := '';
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
var
  Code, Waited: Integer;
  AppExe: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    AppExe := ExpandConstant('{app}\quicksearch.exe');
    if FileExists(AppExe) then
      Exec(AppExe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
    Waited := 0;
    while CheckForMutexes(WindowMutex) and (Waited < 10000) do
    begin
      Sleep(250);
      Waited := Waited + 250;
    end;
  end
  else if CurUninstallStep = usPostUninstall then
  begin
    EnvRemovePath(ExpandConstant('{app}'));
    RegDeleteValue(HKCU, RunKey, 'QuickSearch');
  end;
end;
