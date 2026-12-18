; Instalador de Windows (Inno Setup 6) de la carpeta portable que prepara
; scripts/package-windows.ps1, que lo compila con ISCC y le pasa la marca:
;
;   ISCC /DAppName=Streamlet /DAppId=io.github.waar19.streamlet /DAppVersion=0.5.0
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
; La actualización que lanza la propia app (en silencio, con /update=1) la
; vuelve a abrir al terminar.
Filename: "{app}\bin\{#ExeName}"; Flags: nowait runasoriginaluser; Check: IsAppUpdate

[CustomMessages]
spanish.UpdateTitle=Actualizar %1
english.UpdateTitle=Update %1
spanish.UpdateButton=&Actualizar
english.UpdateButton=&Update
spanish.ReinstallButton=&Reinstalar
english.ReinstallButton=&Reinstall
spanish.UpdateReady=Ya tienes instalada la versión %1. Se actualizará a la %2.%n%nTu configuración y tus escenas se conservan. Si %3 está abierta, se cerrará.
english.UpdateReady=Version %1 is installed. It will be updated to %2.%n%nYour settings and scenes are kept. If %3 is open, it will be closed.
spanish.ReinstallReady=La versión %1 ya está instalada. Se volverá a instalar.%n%nTu configuración y tus escenas se conservan.
english.ReinstallReady=Version %1 is already installed. It will be reinstalled.%n%nYour settings and scenes are kept.
spanish.DowngradeAsk=Ya tienes instalada la versión %1, más nueva que esta (%2).%n%n¿Instalar igualmente la versión anterior?
english.DowngradeAsk=Version %1 is installed, newer than this one (%2).%n%nInstall the older version anyway?

[Code]
var
  InstalledVersion: String;

{ La versión instalada (la del desinstalador en el registro), o vacía. }
function GetInstalledVersion(): String;
var
  Key: String;
begin
  Result := '';
  Key := 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#AppId}_is1';
  if not RegQueryStringValue(HKCU, Key, 'DisplayVersion', Result) then
    RegQueryStringValue(HKLM, Key, 'DisplayVersion', Result);
end;

{ Siguiente número de una versión «1.2.3» (lo consume de Text). }
function NextVersionPart(var Text: String): Integer;
var
  Dot: Integer;
begin
  Dot := Pos('.', Text);
  if Dot = 0 then begin
    Result := StrToIntDef(Text, 0);
    Text := '';
  end else begin
    Result := StrToIntDef(Copy(Text, 1, Dot - 1), 0);
    Text := Copy(Text, Dot + 1, Length(Text));
  end;
end;

{ <0 si A es anterior a B, 0 si es la misma, >0 si es posterior. }
function CompareVersions(A, B: String): Integer;
var
  I, PartA, PartB: Integer;
begin
  Result := 0;
  for I := 1 to 3 do begin
    PartA := NextVersionPart(A);
    PartB := NextVersionPart(B);
    if PartA <> PartB then begin
      Result := PartA - PartB;
      Exit;
    end;
  end;
end;

{ La app lanzó este instalador para actualizarse (ver src/update.rs). }
function IsAppUpdate(): Boolean;
begin
  Result := ExpandConstant('{param:update|0}') = '1';
end;

function InitializeSetup(): Boolean;
begin
  Result := True;
  InstalledVersion := GetInstalledVersion();
  if (InstalledVersion <> '') and (CompareVersions(InstalledVersion, '{#AppVersion}') > 0) and not WizardSilent() then
    Result := MsgBox(FmtMessage(CustomMessage('DowngradeAsk'), [InstalledVersion, '{#AppVersion}']), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
end;

procedure InitializeWizard();
begin
  if InstalledVersion <> '' then
    WizardForm.Caption := FmtMessage(CustomMessage('UpdateTitle'), ['{#AppName}']);
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpReady) and (InstalledVersion <> '') then begin
    if CompareVersions(InstalledVersion, '{#AppVersion}') = 0 then begin
      WizardForm.ReadyLabel.Caption := FmtMessage(CustomMessage('ReinstallReady'), [InstalledVersion]);
      WizardForm.NextButton.Caption := CustomMessage('ReinstallButton');
    end else begin
      WizardForm.ReadyLabel.Caption := FmtMessage(CustomMessage('UpdateReady'), [InstalledVersion, '{#AppVersion}', '{#AppName}']);
      WizardForm.NextButton.Caption := CustomMessage('UpdateButton');
    end;
  end;
end;
