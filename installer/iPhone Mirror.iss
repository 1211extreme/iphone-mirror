#define AppName "iPhone Mirror"
#define AppVersion "1.0.0"

[Setup]
AppId={{AE3F2E61-AAB4-43CA-A578-5E3507A79C8E}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} 1.0
AppPublisher={#AppName}
DefaultDirName={localappdata}\Programs\{#AppName}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.17763
DisableWelcomePage=yes
DisableProgramGroupPage=yes
WizardStyle=modern
AppMutex=Local\iPhoneMirror-8D692895
CloseApplications=yes
RestartApplications=no
UninstallDisplayIcon={app}\iPhone Mirror.exe
UninstallDisplayName={#AppName}
SetupIconFile=..\assets\iphone-mirror.ico
VersionInfoVersion={#AppVersion}
VersionInfoDescription={#AppName} Setup
VersionInfoCopyright=Includes code by Zenvy Zenshiro. GPL-3.0-only.
OutputDir=..\dist
OutputBaseFilename=iPhone Mirror Setup
Compression=lzma2
SolidCompression=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "vi"; MessagesFile: "Vietnamese.isl"

[Files]
Source: "..\target\release\iphone-mirror.exe"; DestDir: "{app}"; DestName: "iPhone Mirror.exe"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\THIRD-PARTY.md"; DestDir: "{app}"; DestName: "THIRD-PARTY.txt"; Flags: ignoreversion
Source: "..\target\setup-notices\*"; DestDir: "{app}\Licenses"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autodesktop}\iPhone Mirror"; Filename: "{app}\iPhone Mirror.exe"; WorkingDir: "{app}"
Name: "{autoprograms}\iPhone Mirror"; Filename: "{app}\iPhone Mirror.exe"; WorkingDir: "{app}"

[Run]
Filename: "{app}\iPhone Mirror.exe"; Description: "{cm:LaunchProgram,iPhone Mirror}"; Flags: nowait postinstall skipifsilent
