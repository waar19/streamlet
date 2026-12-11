; Instalador de Windows (Inno Setup 6) de la carpeta portable que prepara
; scripts/package-windows.ps1, que lo compila con ISCC y le pasa la marca:
;
;   ISCC /DAppName=Streamlet /DAppId=io.github.waar19.streamlet /DAppVersion=0.4.0
;        /DAppRepo=https://... /DExeName=streamlet.exe /DSourceDir=dist\Streamlet
;        /DIconFile=packaging\windows\io.github.waar19.streamlet.ico /DOutputDir=dist
;        packaging\windows\installer.iss
;
; Se instala para el usuario, sin permisos de administrador, en
; %LOCALAPPDATA%\Programs\<AppName>, con acceso en Inicio (y en el escritorio si
; se marca) y desinstalador en Configuración → Aplicaciones. Instalar una
; versión nueva encima la actualiza; la configuración (%APPDATA%\<AppName>) no
; se toca, tampoco al desinstalar.
;
; El icono .ico sale del PNG de Linux (packaging/linux/<AppId>.png) con Pillow,
; en tamaños de 16 a 256 px.

#ifndef AppName
  #error Falta /DAppName
#endif

[Setup]
AppId={#AppId}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppName}
AppPublisherURL={#AppRepo}
AppSupportURL={#AppRepo}/issues
AppUpdatesURL={#AppRepo}/releases
DefaultDirName={autopf}\{#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
OutputDir={#OutputDir}
OutputBaseFilename={#AppName}-{#AppVersion}-windows-x86_64-setup
SetupIconFile={#IconFile}
UninstallDisplayIcon={app}\{#AppName}.ico
UninstallDisplayName={#AppName}
Compression=lzma2/max
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 2004: el audio de cada aplicación necesita su captura por proceso.
MinVersion=10.0.19041
WizardStyle=modern
; Si la app está abierta, se cierra antes de actualizar.
CloseApplications=yes
RestartApplications=no
ShowLanguageDialog=auto

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[InstallDelete]
; Al actualizar, fuera la versión anterior: un plugin de GStreamer que ya no
; viene no debe quedarse cargándose.
Type: filesandordirs; Name: "{app}\bin"
Type: filesandordirs; Name: "{app}\lib"
Type: filesandordirs; Name: "{app}\libexec"

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#IconFile}"; DestDir: "{app}"; DestName: "{#AppName}.ico"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\bin\{#ExeName}"; IconFilename: "{app}\{#AppName}.ico"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\bin\{#ExeName}"; IconFilename: "{app}\{#AppName}.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\bin\{#ExeName}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent
