; WatchTower installer (Inno Setup 6.0.5 or later).
; Built by build-installer.ps1, which passes the version:
;   ISCC.exe /DAppVersion=4.3.0 installer\WatchTower.iss
;
; What it does: copies WatchTower to the user's own programs folder (%LOCALAPPDATA%\Programs\WatchTower,
; no administrator rights and no Windows prompt) or, when the user picks "Install for all users",
; to Program Files. It adds a Start menu shortcut (and an optional desktop shortcut), installs the
; Microsoft Edge WebView2 Runtime only if Windows does not have it yet, registers a normal
; uninstaller in Settings > Apps, and leaves the user's settings in %APPDATA%\WatchTower untouched.

#ifndef AppVersion
  #define AppVersion "4.3.0"
#endif
#define AppName "WatchTower"
#define AppExe "WatchTower.exe"

[Setup]
; Never change AppId: Windows uses it to recognise upgrades and the uninstaller entry.
AppId={{5EEE21C1-9BDB-44BC-8AE4-F1A7F4F04BF6}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=WatchTower
AppCopyright=Copyright (C) WatchTower contributors. Licensed under the GNU GPL v3.
AppComments=The control center for your Windows PC.
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
DisableReadyPage=yes
DisableWelcomePage=no
; No language dialog: the wizard follows the Windows display language, also on updates.
ShowLanguageDialog=no
LanguageDetectionMethod=uilanguage
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
; 64-bit Windows 10 (1809) or later only.
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
MinVersion=10.0.17763
WizardStyle=modern
WizardImageFile=wizard.bmp
WizardSmallImageFile=wizard-small.bmp
SetupIconFile=..\resources\watchtower.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
UninstallFilesDir={app}\uninstall
LicenseFile=..\LICENSE
OutputDir=..\..\dist
OutputBaseFilename={#AppName}-Setup-{#AppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
CloseApplications=yes
RestartApplications=no
VersionInfoVersion={#AppVersion}.0
VersionInfoTextVersion={#AppVersion}
VersionInfoProductTextVersion={#AppVersion}
VersionInfoCompany={#AppName}
VersionInfoDescription={#AppName} Setup
VersionInfoProductName={#AppName}
VersionInfoCopyright=Copyright (C) WatchTower contributors

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "portuguese"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "italian"; MessagesFile: "compiler:Languages\Italian.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "german"; MessagesFile: "compiler:Languages\German.isl"
Name: "dutch"; MessagesFile: "compiler:Languages\Dutch.isl"
Name: "polish"; MessagesFile: "compiler:Languages\Polish.isl"
Name: "turkish"; MessagesFile: "compiler:Languages\Turkish.isl"
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "ukrainian"; MessagesFile: "compiler:Languages\Ukrainian.isl"

[CustomMessages]
english.AppTagline=The control center for your Windows PC
english.RunWebView=Installing the Microsoft Edge WebView2 Runtime...
english.MissingWebView=WatchTower needs the Microsoft Edge WebView2 Runtime, and Setup could not install it automatically.%n%nPlease install it from https://developer.microsoft.com/microsoft-edge/webview2/ and then open WatchTower again.

spanish.AppTagline=El centro de control de tu PC con Windows
spanish.RunWebView=Instalando Microsoft Edge WebView2 Runtime...
spanish.MissingWebView=WatchTower necesita Microsoft Edge WebView2 Runtime y el programa de instalación no ha podido instalarlo automáticamente.%n%nInstálalo desde https://developer.microsoft.com/microsoft-edge/webview2/ y vuelve a abrir WatchTower.

portuguese.AppTagline=A central de controle do seu PC com Windows
portuguese.RunWebView=Instalando o Microsoft Edge WebView2 Runtime...
portuguese.MissingWebView=O WatchTower precisa do Microsoft Edge WebView2 Runtime e o instalador não conseguiu instalá-lo automaticamente.%n%nInstale-o em https://developer.microsoft.com/microsoft-edge/webview2/ e abra o WatchTower novamente.

italian.AppTagline=Il centro di controllo del tuo PC Windows
italian.RunWebView=Installazione di Microsoft Edge WebView2 Runtime...
italian.MissingWebView=WatchTower richiede Microsoft Edge WebView2 Runtime e il programma di installazione non è riuscito a installarlo automaticamente.%n%nInstallalo da https://developer.microsoft.com/microsoft-edge/webview2/ e riapri WatchTower.

french.AppTagline=Le centre de contrôle de votre PC Windows
french.RunWebView=Installation de Microsoft Edge WebView2 Runtime...
french.MissingWebView=WatchTower a besoin de Microsoft Edge WebView2 Runtime et le programme d'installation n'a pas pu l'installer automatiquement.%n%nInstallez-le depuis https://developer.microsoft.com/microsoft-edge/webview2/ puis rouvrez WatchTower.

german.AppTagline=Die Zentrale für Ihren Windows-PC
german.RunWebView=Microsoft Edge WebView2 Runtime wird installiert...
german.MissingWebView=WatchTower benötigt die Microsoft Edge WebView2 Runtime, und Setup konnte sie nicht automatisch installieren.%n%nBitte installieren Sie sie von https://developer.microsoft.com/microsoft-edge/webview2/ und öffnen Sie WatchTower dann erneut.

dutch.AppTagline=Het bedieningscentrum voor je Windows-pc
dutch.RunWebView=Microsoft Edge WebView2 Runtime wordt geïnstalleerd...
dutch.MissingWebView=WatchTower heeft Microsoft Edge WebView2 Runtime nodig en Setup kon deze niet automatisch installeren.%n%nInstalleer deze via https://developer.microsoft.com/microsoft-edge/webview2/ en open WatchTower daarna opnieuw.

polish.AppTagline=Centrum sterowania Twoim komputerem z Windows
polish.RunWebView=Instalowanie Microsoft Edge WebView2 Runtime...
polish.MissingWebView=WatchTower wymaga Microsoft Edge WebView2 Runtime, a program instalacyjny nie mógł go zainstalować automatycznie.%n%nZainstaluj go ze strony https://developer.microsoft.com/microsoft-edge/webview2/ i otwórz WatchTower ponownie.

turkish.AppTagline=Windows bilgisayarınızın kontrol merkezi
turkish.RunWebView=Microsoft Edge WebView2 Runtime yükleniyor...
turkish.MissingWebView=WatchTower, Microsoft Edge WebView2 Runtime'a ihtiyaç duyar ve Kurulum bunu otomatik olarak yükleyemedi.%n%nLütfen https://developer.microsoft.com/microsoft-edge/webview2/ adresinden yükleyin ve ardından WatchTower'ı yeniden açın.

japanese.AppTagline=Windows PC のコントロールセンター
japanese.RunWebView=Microsoft Edge WebView2 ランタイムをインストールしています...
japanese.MissingWebView=WatchTower には Microsoft Edge WebView2 ランタイムが必要ですが、セットアップは自動的にインストールできませんでした。%n%nhttps://developer.microsoft.com/microsoft-edge/webview2/ からインストールしてから、WatchTower をもう一度開いてください。

russian.AppTagline=Центр управления вашим ПК с Windows
russian.RunWebView=Установка Microsoft Edge WebView2 Runtime...
russian.MissingWebView=WatchTower требуется Microsoft Edge WebView2 Runtime, но программе установки не удалось установить её автоматически.%n%nУстановите её с https://developer.microsoft.com/microsoft-edge/webview2/ и снова откройте WatchTower.

ukrainian.AppTagline=Центр керування вашим ПК з Windows
ukrainian.RunWebView=Встановлення Microsoft Edge WebView2 Runtime...
ukrainian.MissingWebView=WatchTower потребує Microsoft Edge WebView2 Runtime, але програмі встановлення не вдалося встановити її автоматично.%n%nВстановіть її з https://developer.microsoft.com/microsoft-edge/webview2/ і знову відкрийте WatchTower.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\resources\WebView2Loader.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
; Official Microsoft Edge WebView2 Evergreen Bootstrapper (signed by Microsoft). Only extracted and run
; when Windows does not already have the WebView2 Runtime.
Source: "redist\MicrosoftEdgeWebView2Setup.exe"; DestDir: "{tmp}"; DestName: "MicrosoftEdgeWebview2Setup.exe"; Flags: deleteafterinstall ignoreversion; Check: NeedsWebView2

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; AppUserModelID: "WatchTower.App"; Comment: "{cm:AppTagline}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; AppUserModelID: "WatchTower.App"; Comment: "{cm:AppTagline}"; Tasks: desktopicon

[Run]
Filename: "{code:WebView2Setup}"; Parameters: "/silent /install"; StatusMsg: "{cm:RunWebView}"; Check: NeedsWebView2 and WebView2SetupTrusted; Flags: waituntilterminated
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallDelete]
Type: filesandordirs; Name: "{localappdata}\WatchTower\webview"
Type: dirifempty; Name: "{localappdata}\WatchTower"
; Never shipped by a normal install; holds the WebView2 bootstrapper copy used during an all-users install.
Type: filesandordirs; Name: "{app}\update"

[Code]
const
  WebView2Key = 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  WebView2Key32 = 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';

function HasWebView2In(Root: Integer; Key: String): Boolean;
var
  V: String;
begin
  Result := RegQueryStringValue(Root, Key, 'pv', V) and (V <> '') and (V <> '0.0.0.0');
end;

{ Microsoft's documented check: the runtime's version under EdgeUpdate, per machine or per user. }
function NeedsWebView2: Boolean;
begin
  Result := not (HasWebView2In(HKLM, WebView2Key32) or HasWebView2In(HKLM, WebView2Key) or
                 HasWebView2In(HKCU, WebView2Key));
end;

{ Where the WebView2 bootstrapper runs from. Setup's temporary folder is inside the user's %TEMP%, which any
  program running as the user can change: fine for a per-user install (Setup is not elevated), but an
  all-users install runs elevated, so there it is copied into an administrators-only folder of the install
  location and checked and run from that copy. }
function WebView2Setup(Param: String): String;
begin
  if IsAdminInstallMode then
    Result := ExpandConstant('{app}\update\MicrosoftEdgeWebview2Setup.exe')
  else
    Result := ExpandConstant('{tmp}\MicrosoftEdgeWebview2Setup.exe');
end;

{ The bundled bootstrapper only runs if Windows says it is signed by Microsoft. PowerShell gets only its own
  modules (an elevated PowerShell would otherwise look in the user's Documents\WindowsPowerShell\Modules first). }
function WebView2SetupTrusted: Boolean;
var
  F: String;
  Code: Integer;
begin
  F := WebView2Setup('');
  if IsAdminInstallMode then
  begin
    ForceDirectories(ExtractFileDir(F));
    DeleteFile(F);
    if not FileCopy(ExpandConstant('{tmp}\MicrosoftEdgeWebview2Setup.exe'), F, False) then
    begin
      Log('Could not copy the WebView2 bootstrapper into the install folder: not running it.');
      Result := False;
      Exit;
    end;
  end;
  Result := Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -Command "$env:PSModulePath = $PSHOME + ''\Modules''; ' +
    'Import-Module ($PSHOME + ''\Modules\Microsoft.PowerShell.Security''); ' +
    '$s = Microsoft.PowerShell.Security\Get-AuthenticodeSignature -LiteralPath ''' + F + '''; ' +
    'if ($s.Status -eq ''Valid'' -and $s.SignerCertificate.Subject -match ''O=Microsoft Corporation'') { exit 0 } else { exit 1 }"',
    '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
  if not Result then
    Log('The WebView2 bootstrapper is not signed by Microsoft: not running it.');
end;

{ Close a running WatchTower (and its WebView2 helper processes) before installing over it. }
procedure CloseRunningApp;
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM WatchTower.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  { Its WebView2 child processes take a moment to exit and release the profile folder. }
  Sleep(1500);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  CloseRunningApp;
  Result := '';
end;

{ Close a running WatchTower before uninstalling, so the executable can be removed. }
function InitializeUninstall(): Boolean;
begin
  CloseRunningApp;
  Result := True;
end;

{ WebView2 keeps its helper processes (and the profile folder under %LOCALAPPDATA%\WatchTower\webview)
  alive for several seconds after the app closes, so the cache is removed a little later, unless
  WatchTower is already running again by then. Settings in %APPDATA%\WatchTower are kept. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Code: Integer;
  Profile, Parent, CmdLine: String;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    Profile := ExpandConstant('{localappdata}\WatchTower\webview');
    Parent := ExpandConstant('{localappdata}\WatchTower');
    if DirExists(Parent) then
    begin
      CmdLine := '/C ping -n 15 127.0.0.1 >nul & (tasklist /FI "IMAGENAME eq WatchTower.exe" 2>nul | find /I "WatchTower.exe" >nul || (rmdir /s /q "' +
        Profile + '" & rmdir "' + Parent + '" 2>nul))';
      Exec(ExpandConstant('{cmd}'), CmdLine, '', SW_HIDE, ewNoWait, Code);
    end;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssDone then
  begin
    { Remove the temporary WebView2 bootstrapper copy made for an all-users install. }
    DelTree(ExpandConstant('{app}\update'), True, True, True);
    if NeedsWebView2 then
    begin
      if WizardSilent then
        Log('WatchTower still needs the Microsoft Edge WebView2 Runtime after Setup finished.')
      else
        MsgBox(ExpandConstant('{cm:MissingWebView}'), mbError, MB_OK);
    end;
  end;
end;
