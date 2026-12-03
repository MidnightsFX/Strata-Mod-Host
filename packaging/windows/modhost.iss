; Inno Setup script for the Windows installer. The release workflow builds it with
;   iscc /DAppVersion=1.2.3 packaging\windows\modhost.iss
; after cargo build --release, and it lands in dist\.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{872793F4-B6CB-486F-8BB3-67D10AA0D04A}
AppName=ModHost
AppVersion={#AppVersion}
AppPublisher=MidnightsFX
AppPublisherURL=https://github.com/MidnightsFX/PrivateModHost
AppSupportURL=https://github.com/MidnightsFX/PrivateModHost/issues
; Per-user, because modhost keeps packages\ and data\ in its own folder, which must stay writable.
PrivilegesRequired=lowest
DefaultDirName={autopf}\ModHost
DefaultGroupName=ModHost
DisableProgramGroupPage=yes
SourceDir=..\..
OutputDir=dist
OutputBaseFilename=modhost-{#AppVersion}-windows-x64-setup
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
UninstallDisplayIcon={app}\modhost.exe

[Files]
Source: "target\release\modhost.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "modhost.example.yaml"; DestDir: "{app}"; Flags: ignoreversion

[Dirs]
Name: "{app}\packages"

[Icons]
Name: "{group}\ModHost"; Filename: "{app}\modhost.exe"; WorkingDir: "{app}"
Name: "{group}\ModHost folder"; Filename: "{app}"

[Run]
Filename: "{app}\modhost.exe"; WorkingDir: "{app}"; Description: "Start ModHost"; Flags: postinstall nowait skipifsilent
