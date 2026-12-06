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
; lzma2/ultra64 (diccionario de 64 MB) es el nivel máximo de Inno Setup. El
; proceso aparte permite usar esa memoria al comprimir y acelera un poco en x64.
Compression=lzma2/ultra64
LZMAUseSeparateProcess=yes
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
Source: "{#DistDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion; Check: InstallBundledFfmpeg
Source: "{#DistDir}\ffprobe.exe"; DestDir: "{app}"; Flags: ignoreversion; Check: InstallBundledFfmpeg
Source: "{#DistDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion isreadme
Source: "{#DistDir}\FFmpeg-LICENCIA.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\FUENTE-LICENCIA.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{group}\Desinstalar {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
var
  FfmpegPage: TInputOptionWizardPage;

// FFmpeg y ffprobe solo sirven si están los dos: la app usa esa pareja para
// convertir y para leer los metadatos de la biblioteca.
function FfmpegInPath(): Boolean;
begin
  Result := (FileSearch('ffmpeg.exe', GetEnv('PATH')) <> '') and
            (FileSearch('ffprobe.exe', GetEnv('PATH')) <> '');
end;

// Decide si se copian ffmpeg.exe/ffprobe.exe incluidas. Devuelve True cuando
// no se encontró FFmpeg en el PATH o cuando el usuario eligió la copia local.
function InstallBundledFfmpeg(): Boolean;
begin
  Result := True;
  if FfmpegPage <> nil then
    Result := FfmpegPage.Values[1];
end;

procedure InitializeWizard();
var
  Page: TInputOptionWizardPage;
begin
  if not FfmpegInPath() then
    exit;

  Page := CreateInputOptionPage(wpWelcome,
    'FFmpeg ya está instalado',
    'Se encontraron ffmpeg.exe y ffprobe.exe en el PATH de Windows.',
    'Neko ScreenRecorder puede usar esa copia del sistema o instalar la suya ' +
    'propia junto al programa. La copia incluida garantiza una versión reciente ' +
    'con soporte para NVENC, AV1 y lectura de metadatos.',
    True, False);
  Page.Add('Usar el FFmpeg que ya está en el PATH (no instalar otra copia)');
  Page.Add('Instalar también la copia que incluye el instalador');
  Page.Values[0] := True;
  FfmpegPage := Page;
end;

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
