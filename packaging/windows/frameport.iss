; Installs Frameport for one user, without administrator rights.
;
; Inno Setup, because the updater needs an unattended per-user installer that
; replaces the program in place, and because its uninstaller sits beside the
; program, where crates/update looks for it. An MSI has neither.
;
;   ISCC /DVersion=1.2.3 [/DSigned "/Sfrsign=..."] packaging\windows\frameport.iss

#ifndef Version
  #error Pass the version with /DVersion
#endif
#if Pos("-", Version) > 0
  #define NumericVersion Copy(Version, 1, Pos("-", Version) - 1)
#else
  #define NumericVersion Version
#endif
#define Root AddBackslash(SourcePath) + "..\.."

[Setup]
; Identifies earlier installations. Never change it.
AppId={{8C0B1D5E-6A0F-4E5B-9C3B-2F7F5D0E41A7}
AppName=Frameport
AppVersion={#Version}
AppVerName=Frameport {#Version}
AppPublisher=Frameport
AppPublisherURL=https://github.com/KibbeWater/frameport
AppSupportURL=https://github.com/KibbeWater/frameport/issues
VersionInfoVersion={#NumericVersion}
VersionInfoDescription=Frameport Setup
PrivilegesRequired=lowest
DefaultDirName={autopf}\Frameport
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
LicenseFile={#Root}\LICENSE
SetupIconFile={#Root}\dist\icon\Frameport.ico
UninstallDisplayIcon={app}\Frameport.ico
OutputDir={#Root}\dist\packages
OutputBaseFilename=Frameport-{#Version}-windows-x64-setup
WizardStyle=modern
WizardImageFile={#Root}\dist\icon\wizard-side-*.png
WizardSmallImageFile={#Root}\dist\icon\wizard-small-*.png
SolidCompression=yes
ChangesEnvironment=yes
CloseApplications=force
RestartApplications=no
#ifdef Signed
; Signs the uninstaller as well, which cannot be done afterwards.
SignTool=frsign $f
SignedUninstaller=yes
#endif

[Tasks]
Name: "path"; Description: "Use the frameport command in terminals and by agents (adds it to PATH)"
Name: "login"; Description: "Start Frameport when I sign in"; Check: not IsUpgrade
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[InstallDelete]
; Files that a newer version no longer has must not stay.
Type: filesandordirs; Name: "{app}\skill"
Type: filesandordirs; Name: "{app}\schemas"
Type: filesandordirs; Name: "{app}\docs"

[Files]
Source: "{#Root}\dist\bin\frameport.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\dist\bin\frameport-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\dist\share\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs
Source: "{#Root}\dist\icon\Frameport.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Frameport"; Filename: "{app}\frameport-desktop.exe"; IconFilename: "{app}\Frameport.ico"
Name: "{autodesktop}\Frameport"; Filename: "{app}\frameport-desktop.exe"; IconFilename: "{app}\Frameport.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\frameport-desktop.exe"; Description: "Open Frameport"; Flags: nowait postinstall skipifsilent
; The app exits for an automatic update and relies on this. A silent first
; installation starts nothing.
Filename: "{app}\frameport-desktop.exe"; Flags: nowait; Check: IsSilentUpgrade

[Code]
const
  EnvironmentKey = 'Environment';
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  ApprovedKey = 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run';
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{8C0B1D5E-6A0F-4E5B-9C3B-2F7F5D0E41A7}_is1';

var
  Upgrade: Boolean;

function InitializeSetup: Boolean;
begin
  { Decided now, because the installation itself creates this key. }
  Upgrade := RegKeyExists(HKCU, UninstallKey);
  Result := True;
end;

function IsUpgrade: Boolean;
begin
  Result := Upgrade;
end;

function IsSilentUpgrade: Boolean;
begin
  Result := Upgrade and WizardSilent;
end;

procedure RunCli(Arguments: String);
var
  Code: Integer;
begin
  if Exec(ExpandConstant('{app}\frameport.exe'), Arguments, '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Log('frameport ' + Arguments + ' ended with ' + IntToStr(Code))
  else
    Log('frameport ' + Arguments + ' did not start');
end;

{ PATH without our folder. Other entries keep their order and spelling. }
function PathWithout(Path, Folder: String): String;
var
  Entry: String;
  At: Integer;
begin
  Result := '';
  while Path <> '' do
  begin
    At := Pos(';', Path);
    if At = 0 then
      At := Length(Path) + 1;
    Entry := Copy(Path, 1, At - 1);
    Delete(Path, 1, At);
    if (Entry <> '') and (CompareText(RemoveBackslashUnlessRoot(Entry), Folder) <> 0) then
    begin
      if Result <> '' then
        Result := Result + ';';
      Result := Result + Entry;
    end;
  end;
end;

procedure SetPath(Wanted: Boolean);
var
  Before, After, Folder: String;
begin
  Folder := ExpandConstant('{app}');
  if not RegQueryStringValue(HKCU, EnvironmentKey, 'Path', Before) then
  begin
    { Never replace a value that exists but cannot be read. }
    if RegValueExists(HKCU, EnvironmentKey, 'Path') then
    begin
      Log('PATH cannot be read and stays as it is');
      Exit;
    end;
    Before := '';
  end;
  After := PathWithout(Before, Folder);
  if Wanted then
  begin
    if After <> '' then
      After := After + ';';
    After := After + Folder;
  end;
  { Expandable, because other entries may contain variables. }
  if After <> Before then
    if not RegWriteExpandStringValue(HKCU, EnvironmentKey, 'Path', After) then
      Log('PATH could not be changed');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  { The service has no window that Setup could close. Unfinished shots
    continue when it starts again. }
  if FileExists(ExpandConstant('{app}\frameport.exe')) then
    RunCli('service stop --now');
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep <> ssPostInstall then
    Exit;
  SetPath(WizardIsTaskSelected('path'));
  if not Upgrade then
  begin
    { The app creates the startup entry from this setting after its first run. }
    if WizardIsTaskSelected('login') then
      RunCli('settings set launch_at_login true')
    else
      RunCli('settings set launch_at_login false');
    RunCli('service stop --now');
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Code: Integer;
  Data: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    { The app would keep its own file in use. }
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM frameport-desktop.exe', '', SW_HIDE,
      ewWaitUntilTerminated, Code);
    RunCli('service stop --now');
    SetPath(False);
    RegDeleteValue(HKCU, RunKey, 'Frameport');
    RegDeleteValue(HKCU, ApprovedKey, 'Frameport');
  end;
  if CurUninstallStep = usPostUninstall then
  begin
    Data := ExpandConstant('{localappdata}\Frameport');
    if DirExists(Data) and not UninstallSilent then
      if MsgBox('Also delete the queue, profiles, paired devices and caches of Frameport?' + #13#10 +
        'Finished videos in your own folders are not touched.', mbConfirmation,
        MB_YESNO or MB_DEFBUTTON2) = IDYES then
        DelTree(Data, True, True, True);
  end;
end;
