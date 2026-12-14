; Skrip Installer Inno Setup untuk iLoveLOKAL
; Mengemas target\release\iLoveLOKAL.exe menjadi installer_output\Setup_iLoveLOKAL.exe

#define MyAppName "iLoveLOKAL"
#define MyAppVersion "1.0.0"
#define MyAppPublisher "iLoveLOKAL Contributors"
#define MyAppURL "https://github.com/dappahsn/iLoveLOKAL"
#define MyAppExeName "iLoveLOKAL.exe"

[Setup]
AppId={{8D4F6A2E-9C1B-4E73-A5F0-3B2E1D9C8A74}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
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
Source: "assets\app.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; Shortcut di Start Menu (otomatis terindeks beserta ikonnya oleh Windows Search)
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; Comment: "iLoveLOKAL - Kompres PDF, Gambar, dan File 100% Lokal (Offline)"
; Shortcut di Desktop / Home (aktif secara default)
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; Tasks: desktopicon; Comment: "iLoveLOKAL - Kompres PDF, Gambar, dan File 100% Lokal (Offline)"

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
