; Instalador de Neko ScreenRecorder (Inno Setup 6.6 o superior, por el tema oscuro).
;
; Se compila con setup\Crear-Setup.cmd (o con ISCC.exe neko-setup.iss).
; Toma los archivos de dist\NekoScreenRecorder, que prepara Crear-Paquete.ps1:
; si falta algo, compílalo antes.

#define AppName "Neko ScreenRecorder"
#define AppVersion "1.0.0"
#define AppPublisher "Neko"
#define AppExe "neko-screen-recorder.exe"
#define DistDir "..\dist\NekoScreenRecorder"

[Setup]
AppId={{8D0B3F1A-6C42-4E77-9A15-3F60C8D4B7E2}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
VersionInfoVersion=1.0.0.0
VersionInfoDescription=Instalador de {#AppName}
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}
DefaultDirName={autopf}\NekoScreenRecorder
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableWelcomePage=no
; Por usuario: no pide administrador, igual que el instalador en PowerShell.
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=NekoScreenRecorder-{#AppVersion}-Setup
SetupIconFile=assets\neko.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName} {#AppVersion}
LicenseFile=..\LICENSE
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern dark
WizardImageFile=assets\wizard-dark.png
WizardSmallImageFile=assets\wizard-small.png
WizardImageStretch=yes
; Inno usa $BBGGRR: #25292C -> $2C2925 (fondo del emblema).
WizardImageBackColor=$2C2925
WizardSmallImageBackColor=$2C2925
CloseApplications=yes
RestartApplications=no
SetupLogging=yes
MinVersion=10.0
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ShowLanguageDialog=no
LanguageDetectionMethod=none

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#DistDir}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\ffprobe.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion isreadme
Source: "{#DistDir}\FFmpeg-LICENCIA.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{group}\Desinstalar {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
// El .exe no se puede reemplazar ni borrar con la app abierta.
procedure KillApp();
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{cmd}'), '/c taskkill /F /IM {#AppExe} >nul 2>&1', '',
       SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function InitializeSetup(): Boolean;
begin
  KillApp();
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    KillApp();
end;
