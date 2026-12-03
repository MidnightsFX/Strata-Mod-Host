; Inno Setup script for the Windows installer. The release workflow builds it with
;   iscc /DAppVersion=1.2.3 packaging\windows\strata-mod-host.iss
; after cargo build --release, and it lands in dist\.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{872793F4-B6CB-486F-8BB3-67D10AA0D04A}
AppName=Strata Mod Host
AppVersion={#AppVersion}
AppPublisher=MidnightsFX
AppPublisherURL=https://github.com/MidnightsFX/Strata-Mod-Host
AppSupportURL=https://github.com/MidnightsFX/Strata-Mod-Host/issues
; Per-user, because Strata Mod Host keeps packages\ and data\ in its own folder, which must stay writable.
PrivilegesRequired=lowest
DefaultDirName={autopf}\Strata Mod Host
DefaultGroupName=Strata Mod Host
DisableProgramGroupPage=yes
SourceDir=..\..
OutputDir=dist
OutputBaseFilename=strata-mod-host-{#AppVersion}-windows-x64-setup
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
UninstallDisplayIcon={app}\strata-mod-host.exe

[Files]
Source: "target\release\strata-mod-host.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "strata-mod-host.example.yaml"; DestDir: "{app}"; Flags: ignoreversion

[Dirs]
Name: "{app}\packages"

[Icons]
Name: "{group}\Strata Mod Host"; Filename: "{app}\strata-mod-host.exe"; WorkingDir: "{app}"
Name: "{group}\Strata Mod Host folder"; Filename: "{app}"

[Run]
Filename: "{app}\strata-mod-host.exe"; WorkingDir: "{app}"; Description: "Start Strata Mod Host"; Flags: postinstall nowait skipifsilent
