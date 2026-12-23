; AlyDeskAi Windows installer (Inno Setup 6).
; Per-user install, no admin: welcome -> install location
; (default %LOCALAPPDATA%\AlyDeskAi) -> shortcuts/autostart options ->
; install -> optional launch. First launch opens the in-app API-key
; setup screen; keys are stored in Windows Credential Manager, never
; by this installer.
;
; Build: ISCC.exe /DAppVersion=0.4.0 /DSourceDir=<dir with alydeskai.exe> installer\alydeskai.iss
; Note: without code signing, SmartScreen warns on first run
; ("More info" -> "Run anyway"). Signing is a later decision.

#ifndef AppVersion
  #define AppVersion "0.4.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\dist"
#endif

[Setup]
AppId={{8F4C2B6A-1D3E-4A5B-9C7D-A17DE5CA1001}
AppName=AlyDeskAi
AppVersion={#AppVersion}
AppPublisher=Aly Rashad
AppPublisherURL=https://github.com/axox1990/AlyDeskAi
DefaultDirName={localappdata}\AlyDeskAi
DefaultGroupName=AlyDeskAi
DisableProgramGroupPage=no
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=alydeskai-setup-x86_64
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\assets\alydeskai.ico
UninstallDisplayIcon={app}\alydeskai.ico
UninstallDisplayName=AlyDeskAi
CloseApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"
Name: "autostart"; Description: "Start AlyDeskAi when Windows starts"; GroupDescription: "Startup:"; Flags: unchecked

[Files]
Source: "{#SourceDir}\alydeskai.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\alydeskai.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\AlyDeskAi"; Filename: "{app}\alydeskai.exe"; IconFilename: "{app}\alydeskai.ico"
Name: "{group}\Uninstall AlyDeskAi"; Filename: "{uninstallexe}"
Name: "{autodesktop}\AlyDeskAi"; Filename: "{app}\alydeskai.exe"; IconFilename: "{app}\alydeskai.ico"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "AlyDeskAi"; ValueData: """{app}\alydeskai.exe"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\alydeskai.exe"; Description: "Launch AlyDeskAi now (first run opens API-key setup)"; Flags: nowait postinstall skipifsilent

[Code]
{ Backup-before-touch (Win-Lite installer pattern): keep the previous
  executable as alydeskai.exe.bak so an upgrade can be rolled back by
  renaming it, before Setup overwrites anything. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ExistingExe: String;
begin
  Result := '';
  ExistingExe := ExpandConstant('{app}\alydeskai.exe');
  if FileExists(ExistingExe) then
    FileCopy(ExistingExe, ExistingExe + '.bak', False);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
  Provider: Integer;
  Providers: array[0..4] of String;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    if MsgBox('Remove AlyDeskAi API keys and settings too?' + #13#10 +
              'Yes: delete saved keys from Windows Credential Manager and the settings/log folder.' + #13#10 +
              'No: keep them for a future reinstall.',
              mbConfirmation, MB_YESNO) = IDYES then
    begin
      Providers[0] := 'GEMINI_API_KEY';
      Providers[1] := 'NVIDIA_API_KEY';
      Providers[2] := 'DEEPSEEK_API_KEY';
      Providers[3] := 'OPENAI_API_KEY';
      Providers[4] := 'CUSTOM_API_KEY';
      for Provider := 0 to 4 do
        Exec('cmdkey.exe', '/delete:AlyDeskAi/' + Providers[Provider],
             '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
      DelTree(ExpandConstant('{userprofile}\.config\alydeskai'), True, True, True);
    end;
  end;
end;
