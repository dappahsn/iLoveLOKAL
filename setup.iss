; Skrip Installer Inno Setup untuk iLoveLOKAL v2.0.0
; Dilengkapi Zero-Trace Uninstaller (menghapus seluruh file, cache, shortcut, & registri hingga bersih 100%)

#define MyAppName "iLoveLOKAL"
#define MyAppVersion "2.0.0"
#define MyAppPublisher "Muhammad Daffa Husen"
#define MyAppURL "https://github.com/dappahsn/iLoveLOKAL"
#define MyAppExeName "iLoveLOKAL.exe"
#define MyAppMutex "iLoveLOKAL_AppMutex_v1"

[Setup]
AppId={{8D4F6A2E-9C1B-4E73-A5F0-3B2E1D9C8A74}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
AppMutex={#MyAppMutex}
CloseApplications=force
DefaultDirName={autopf}\{#MyAppName}
DisableProgramGroupPage=yes
LicenseFile=LICENSE
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=installer_output
OutputBaseFilename=Setup_iLoveLOKAL
SetupIconFile=assets\app.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; Comment: "iLoveLOKAL - Kompres PDF, Gambar, dan File 100% Lokal (Offline)"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; Tasks: desktopicon; Comment: "iLoveLOKAL - Kompres PDF, Gambar, dan File 100% Lokal (Offline)"

[UninstallDelete]
; Hapus seluruh direktori instalasi beserta isinya
Type: filesandordirs; Name: "{app}"
; Hapus seluruh kemungkinan data/cache di AppData (Roaming, Local, ProgramData)
Type: filesandordirs; Name: "{userappdata}\{#MyAppName}"
Type: filesandordirs; Name: "{localappdata}\{#MyAppName}"
Type: filesandordirs; Name: "{userappdata}\ilovelokal"
Type: filesandordirs; Name: "{localappdata}\ilovelokal"
Type: filesandordirs; Name: "{commonappdata}\{#MyAppName}"
; Pastikan seluruh shortcut di Start Menu & Desktop bersih
Type: files; Name: "{autoprograms}\{#MyAppName}.lnk"
Type: files; Name: "{userprograms}\{#MyAppName}.lnk"
Type: files; Name: "{commonprograms}\{#MyAppName}.lnk"
Type: files; Name: "{autodesktop}\{#MyAppName}.lnk"
Type: files; Name: "{userdesktop}\{#MyAppName}.lnk"
Type: files; Name: "{commondesktop}\{#MyAppName}.lnk"

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
function InitializeUninstall(): Boolean;
var
  ResultCode: Integer;
begin
  // Tutup proses iLoveLOKAL.exe bila masih berjalan agar tidak ada file yang terkunci saat dihapus
  if CheckForMutexes('{#MyAppMutex}') then
  begin
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(300);
  end;
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  AppExePath: String;
  TempBase: String;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    AppExePath := ExpandConstant('{app}\{#MyAppExeName}');

    // Sapu bersih folder aplikasi, AppData, dan file sementara (Temp)
    DelTree(ExpandConstant('{app}'), True, True, True);
    DelTree(ExpandConstant('{userappdata}\{#MyAppName}'), True, True, True);
    DelTree(ExpandConstant('{localappdata}\{#MyAppName}'), True, True, True);
    DelTree(ExpandConstant('{userappdata}\ilovelokal'), True, True, True);
    DelTree(ExpandConstant('{localappdata}\ilovelokal'), True, True, True);
    DelTree(ExpandConstant('{commonappdata}\{#MyAppName}'), True, True, True);

    TempBase := GetEnv('TEMP');
    if TempBase <> '' then
    begin
      DelTree(TempBase + '\iLoveLOKAL*', False, True, True);
      DelTree(TempBase + '\ilovelokal*', False, True, True);
    end;

    // Bersihkan shortcut tersisa di profil User maupun Public
    DeleteFile(ExpandConstant('{autoprograms}\{#MyAppName}.lnk'));
    DeleteFile(ExpandConstant('{userprograms}\{#MyAppName}.lnk'));
    DeleteFile(ExpandConstant('{commonprograms}\{#MyAppName}.lnk'));
    DeleteFile(ExpandConstant('{autodesktop}\{#MyAppName}.lnk'));
    DeleteFile(ExpandConstant('{userdesktop}\{#MyAppName}.lnk'));
    DeleteFile(ExpandConstant('{commondesktop}\{#MyAppName}.lnk'));

    // Bersihkan entri registri aplikasi & riwayat kompatibilitas shell Windows
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\{#MyAppName}');
    RegDeleteKeyIncludingSubkeys(HKLM, 'Software\{#MyAppName}');
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\ilovelokal');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Compatibility Assistant\Store', AppExePath);
  end;
end;
