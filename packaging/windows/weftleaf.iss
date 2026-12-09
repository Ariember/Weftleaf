; Weftleaf Windows x64 Inno Setup 6 Installer Script
;
; Builds `Weftleaf-windows-x64-setup.exe` containing `weftleaf.exe`,
; `weftleafd.exe`, and `weftleaf-cli.exe`.
;
; Defaults to per-user installation (`%LocalAppData%\Programs\Weftleaf`) with
; no UAC prompt, while allowing users to choose per-machine installation
; (`C:\Program Files\Weftleaf`) in interactive mode.
;
; Uninstall removes only installed program binaries, shortcuts, and the
; optional PATH entry — never user vaults or `%AppData%\Weftleaf` profile data.

#ifndef AppVersion
  #define AppVersion "0.3.0"
#endif

#ifndef AppNumericVersion
  #define AppNumericVersion "0.3.0.0"
#endif

#ifndef SourceDir
  #define SourceDir "..\..\target\release"
#endif

#ifndef OutputDir
  #define OutputDir "..\..\target\release"
#endif

#ifndef OutputBaseFilename
  #define OutputBaseFilename "Weftleaf-windows-x64-setup"
#endif

#define AppName "Weftleaf"
#define AppPublisher "Weftleaf"
#define AppURL "https://github.com/Ariember/Weftleaf"
#define AppExeName "weftleaf.exe"

[Setup]
; Stable GUID so upgrades replace the existing installation and update Apps & Features version.
AppId={{B48C17F4-7E91-4B3D-9B2B-5F0F9D8C7A12}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
VersionInfoVersion={#AppNumericVersion}
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppNumericVersion}
VersionInfoDescription={#AppName} Setup
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
AllowNoIcons=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
UsePreviousAppDir=yes
UsePreviousGroup=yes
UsePreviousTasks=yes
UsePreviousPrivileges=yes
#if VER >= 0x06030000
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#else
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
#endif
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile=..\..\crates\weftleaf-desktop\assets\weftleaf.ico
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ChangesEnvironment=yes
CloseApplications=yes
CloseApplicationsFilter=*.exe
RestartApplications=no

[Languages]
#if FileExists(AddBackslash(CompilerPath) + "Languages\ChineseSimplified.isl")
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#endif
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
english.AddToPathTask=Add Weftleaf CLI (weftleaf-cli) to PATH
english.LaunchApp=Launch Weftleaf
#if FileExists(AddBackslash(CompilerPath) + "Languages\ChineseSimplified.isl")
chinesesimplified.AddToPathTask=将 Weftleaf 命令行工具 (weftleaf-cli) 添加到 PATH 环境变量
chinesesimplified.LaunchApp=立即启动 Weftleaf
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "{cm:AddToPathTask}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#SourceDir}\weftleaf.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\weftleafd.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\weftleaf-cli.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{group}\{cm:UninstallProgram,{#AppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchApp}"; Flags: nowait postinstall skipifsilent

[Code]
const
  PathOwnershipKey = 'Software\Weftleaf\Installer\PathEntries';

function NormalizePathToken(const Value: string): string;
begin
  Result := Trim(Value);
  while (Length(Result) > 3) and (Result[Length(Result)] = '\') do
    Delete(Result, Length(Result), 1);
  Result := Uppercase(Result);
end;

procedure GetEnvRegistryLocation(var RootKey: Integer; var SubKey: string);
begin
  if IsAdminInstallMode then
  begin
    RootKey := HKEY_LOCAL_MACHINE;
    SubKey := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  end
  else
  begin
    RootKey := HKEY_CURRENT_USER;
    SubKey := 'Environment';
  end;
end;

function PathContainsEntry(const PathValue, Dir: string): Boolean;
var
  Target, Remaining, Token: string;
  SepPos: Integer;
begin
  Result := False;
  Target := NormalizePathToken(Dir);
  if Target = '' then
    Exit;

  Remaining := PathValue;
  while Remaining <> '' do
  begin
    SepPos := Pos(';', Remaining);
    if SepPos > 0 then
    begin
      Token := Copy(Remaining, 1, SepPos - 1);
      Delete(Remaining, 1, SepPos);
    end
    else
    begin
      Token := Remaining;
      Remaining := '';
    end;

    if NormalizePathToken(Token) = Target then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

procedure AddDirToPath(const Dir: string);
var
  RootKey: Integer;
  SubKey, OrigPath, NewPath: string;
begin
  GetEnvRegistryLocation(RootKey, SubKey);
  if not RegQueryStringValue(RootKey, SubKey, 'Path', OrigPath) then
    OrigPath := '';

  if PathContainsEntry(OrigPath, Dir) then
    Exit;

  if OrigPath = '' then
    NewPath := Dir
  else
    NewPath := OrigPath + ';' + Dir;

  if not RegWriteExpandStringValue(RootKey, SubKey, 'Path', NewPath) then
    Log('Failed to add install directory to PATH: ' + Dir)
  else if not RegWriteStringValue(RootKey, PathOwnershipKey, NormalizePathToken(Dir), Dir) then
  begin
    Log('Failed to record PATH ownership: ' + Dir);
    Log('Keeping the unowned PATH entry to preserve concurrent environment edits');
  end;
end;

procedure RemoveDirFromPath(const Dir: string);
var
  RootKey: Integer;
  SubKey, OrigPath, Remaining, Token, NewPath, Target, OwnedDir: string;
  SepPos, TokenStart, RemoveStart, RemoveLength: Integer;
begin
  GetEnvRegistryLocation(RootKey, SubKey);
  Target := NormalizePathToken(Dir);
  if not RegQueryStringValue(RootKey, PathOwnershipKey, Target, OwnedDir) then
    Exit;
  if NormalizePathToken(OwnedDir) <> Target then
    Exit;
  if not RegQueryStringValue(RootKey, SubKey, 'Path', OrigPath) then
    Exit;

  if Target = '' then
    Exit;

  Remaining := OrigPath;
  TokenStart := 1;
  RemoveStart := 0;
  RemoveLength := 0;

  while Remaining <> '' do
  begin
    SepPos := Pos(';', Remaining);
    if SepPos > 0 then
    begin
      Token := Copy(Remaining, 1, SepPos - 1);
      Delete(Remaining, 1, SepPos);
    end
    else
    begin
      Token := Remaining;
      Remaining := '';
    end;

    if NormalizePathToken(Token) = Target then
    begin
      RemoveStart := TokenStart;
      RemoveLength := Length(Token);
    end;
    TokenStart := TokenStart + Length(Token) + 1;
  end;

  if RemoveStart > 0 then
  begin
    NewPath := OrigPath;
    // The installer appends one entry; remove the last match with one separator.
    if RemoveStart > 1 then
      Delete(NewPath, RemoveStart - 1, RemoveLength + 1)
    else
    begin
      if Length(NewPath) > RemoveLength then
        RemoveLength := RemoveLength + 1;
      Delete(NewPath, 1, RemoveLength);
    end;
    if not RegWriteExpandStringValue(RootKey, SubKey, 'Path', NewPath) then
    begin
      Log('Failed to remove install directory from PATH: ' + Dir);
      Exit;
    end;
  end;
  RegDeleteValue(RootKey, PathOwnershipKey, Target);
  RegDeleteKeyIfEmpty(RootKey, PathOwnershipKey);
end;

procedure StopInstalledDaemon(const AppDir: string);
var
  TargetPath, PsScript, Params: string;
  ResultCode: Integer;
begin
  TargetPath := AddBackslash(AppDir) + 'weftleafd.exe';
  if not FileExists(TargetPath) then
    Exit;

  StringChangeEx(TargetPath, '''', '''''', True);
  PsScript :=
    '$target = ''' + TargetPath + '''; ' +
    'Get-Process -Name ''weftleafd'' -ErrorAction SilentlyContinue | ForEach-Object { ' +
    '  try { if ($_.Path -and ($_.Path -ieq $target)) { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue } } catch {} ' +
    '}; Start-Sleep -Milliseconds 300';
  Params := '-NoProfile -NonInteractive -WindowStyle Hidden -Command "' + PsScript + '"';
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'), Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function PrepareToInstall(var NeedsRestart: Boolean): string;
begin
  StopInstalledDaemon(ExpandConstant('{app}'));
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    if WizardIsTaskSelected('addtopath') then
      AddDirToPath(ExpandConstant('{app}'));
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    StopInstalledDaemon(ExpandConstant('{app}'));
    RemoveDirFromPath(ExpandConstant('{app}'));
  end;
end;
