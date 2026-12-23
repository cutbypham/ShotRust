#ifndef AppVersion
  #define AppVersion "0.1.1"
#endif

[Setup]
AppId={{8F9D4A61-3C2E-4E7A-9B0A-7D4E1C5A2B90}
AppName=ShotRust
AppVersion={#AppVersion}
AppPublisher=cutbypham
AppPublisherURL=https://github.com/cutbypham/ShotRust
AppSupportURL=https://github.com/cutbypham/ShotRust/releases
AppUpdatesURL=https://github.com/cutbypham/ShotRust/releases
DefaultDirName={localappdata}\Programs\ShotRust
PrivilegesRequired=lowest
DefaultGroupName=ShotRust
DisableProgramGroupPage=yes
LicenseFile=..\LICENSE
SetupIconFile=..\assets\shotrust.ico
OutputDir=..\dist
OutputBaseFilename=ShotRust-Setup-v{#AppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\shotrust.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\ShotRust"; Filename: "{app}\shotrust.exe"
Name: "{autodesktop}\ShotRust"; Filename: "{app}\shotrust.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\shotrust.exe"; Description: "{cm:LaunchProgram,ShotRust}"; Flags: nowait postinstall skipifsilent
