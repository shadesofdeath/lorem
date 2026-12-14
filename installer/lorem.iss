; Lorem setup (README §21.3), Inno Setup 6.3 or newer.
;
; `cargo xtask package` compiles this script once per architecture and passes
;   /DArch=x64|x86|arm64       target architecture of the packaged exe
;   /DSourceExe=<path>         the staged Lorem.exe (the same file as in the portable zip)
;   /DAppVersion=<version>     the version from Cargo.toml
;   /O<dist> /FLorem-<version>-<arch>-setup
; By hand, after `cargo build --release --target <triple>`:
;   iscc /DArch=x64 installer\lorem.iss
; then the exe defaults to target\<triple>\release\lorem.exe (arm64: target-arm64\...), the
; version to the exe's ProductVersion (VERSIONINFO, from Cargo.toml) and the output to dist\.
;
; File associations are per user (HKCU, see src/app/filetypes.rs): the optional task runs
; "Lorem.exe /register-filetypes" as the user who started Setup (runasoriginaluser), not as
; the elevated administrator. The uninstaller runs "Lorem.exe /unregister-filetypes" with its
; own credentials: Inno Setup allows runasoriginaluser only in [Run] and ExecAsOriginalUser
; not at uninstall time. With UAC that is the same account (its own HKCU); only when another
; administrator account elevates the uninstaller, that account's associations are cleaned
; instead. Settings, library and playlists (%APPDATA%\Lorem, %LOCALAPPDATA%\Lorem) are not
; installed by Setup and are never deleted.
;
; Encoding: UTF-8 with BOM (Turkish messages below), CRLF line endings.

#if VER < EncodeVer(6, 3, 0)
  #error Inno Setup 6.3 or newer is required (x64compatible architecture identifier)
#endif

#define AppName "Lorem"
#define AppExeName "Lorem.exe"
#define AppURL "https://github.com/shadesofdeath/lorem"
#define RepoDir AddBackslash(SourcePath) + ".."

#ifndef Arch
  #define Arch "x64"
#endif

#if Arch == "x64"
  #define Triple "x86_64-pc-windows-msvc"
  #define TargetDir "target"
  #define ArchAllowed "x64compatible"
#elif Arch == "x86"
  #define Triple "i686-pc-windows-msvc"
  #define TargetDir "target"
  #define ArchAllowed "x86compatible"
#elif Arch == "arm64"
  #define Triple "aarch64-pc-windows-msvc"
  #define TargetDir "target-arm64"
  #define ArchAllowed "arm64"
#else
  #error Arch must be x64, x86 or arm64
#endif

#ifndef SourceExe
  #define SourceExe RepoDir + "\" + TargetDir + "\" + Triple + "\release\lorem.exe"
#endif
#if !FileExists(SourceExe)
  #error SourceExe not found: build the release exe first or pass /DSourceExe=<path to lorem.exe>
#endif

#ifndef AppVersion
  #define AppVersion GetStringFileInfo(SourceExe, "ProductVersion")
#endif
#if GetStringFileInfo(SourceExe, "ProductVersion") != AppVersion
  #error AppVersion differs from the ProductVersion of SourceExe: rebuild the exe
#endif
#define AppVersionNumeric GetVersionNumbersString(SourceExe)

#ifndef OutputDir
  #define OutputDir RepoDir + "\dist"
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "Lorem-" + AppVersion + "-" + Arch + "-setup"
#endif

[Setup]
; One stable AppId for every version and architecture: a new setup upgrades in place.
AppId={{11B988B7-7E1C-4C93-A20A-C8038867D6BA}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppName}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
AppCopyright=GPL-3.0-or-later
VersionInfoVersion={#AppVersionNumeric}
SourceDir={#RepoDir}
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
LicenseFile=LICENSE
SetupIconFile=res\lorem.ico
; The Lorem logo in the wizard's header, one file per DPI step (100 % to 250 %).
WizardSmallImageFile=res\setup\wizard-small-55.png,res\setup\wizard-small-64.png,res\setup\wizard-small-69.png,res\setup\wizard-small-83.png,res\setup\wizard-small-92.png,res\setup\wizard-small-110.png,res\setup\wizard-small-138.png
#if VER >= EncodeVer(6, 6, 0)
; Dynamic style in dark mode: the same logo with a light outline.
WizardSmallImageFileDynamicDark=res\setup\wizard-small-dark-55.png,res\setup\wizard-small-dark-64.png,res\setup\wizard-small-dark-69.png,res\setup\wizard-small-dark-83.png,res\setup\wizard-small-dark-92.png,res\setup\wizard-small-dark-110.png,res\setup\wizard-small-dark-138.png
#endif
DefaultDirName={autopf}\{#AppName}
DisableProgramGroupPage=yes
; Program Files by default; "/CURRENTUSER" on the command line installs for the current
; user only (%LOCALAPPDATA%\Programs\Lorem, no elevation).
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=commandline
ArchitecturesAllowed={#ArchAllowed}
#if Arch != "x86"
ArchitecturesInstallIn64BitMode={#ArchAllowed}
#endif
; Windows 10 1809 or later (README §2).
MinVersion=10.0.17763
; The single-instance mutex of src/app/instance.rs: Setup and Uninstall ask to close Lorem.
AppMutex=Local\Lorem.SingleInstance
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#AppExeName}
Compression=lzma2/max
SolidCompression=yes
#if VER >= EncodeVer(6, 6, 0)
WizardStyle=modern dynamic
#else
WizardStyle=modern
#endif
ShowLanguageDialog=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "turkish"; MessagesFile: "compiler:Languages\Turkish.isl"

[Messages]
; Turkish.isl: "icin" for "için", and the Ready page names "Sonraki" where the button
; reads "Kur".
turkish.SelectDirBrowseLabel=İlerlemek için Sonraki üzerine tıklayın. Farklı bir klasör seçmek için Göz at üzerine tıklayın.
turkish.ReadyLabel2a=Kuruluma başlamak için Kur üzerine, ayarları gözden geçirip değiştirmek için Önceki üzerine tıklayın.
turkish.ReadyLabel2b=Kuruluma başlamak için Kur üzerine tıklayın.

[CustomMessages]
english.FileTypesGroup=File types:
english.FileTypesTask=Register audio &file types (Open with Lorem, Enqueue in Lorem)
english.FileTypesStatus=Registering file types...
turkish.FileTypesGroup=Dosya türleri:
turkish.FileTypesTask=Ses &dosyası türlerini kaydet (Lorem ile aç, Lorem'de sıraya ekle)
turkish.FileTypesStatus=Dosya türleri kaydediliyor...

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "filetypes"; Description: "{cm:FileTypesTask}"; GroupDescription: "{cm:FileTypesGroup}"

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "{#AppExeName}"; Flags: ignoreversion
Source: "LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD_PARTY_LICENSES.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExeName}"; Parameters: "/register-filetypes"; StatusMsg: "{cm:FileTypesStatus}"; Tasks: filetypes; Flags: runasoriginaluser runhidden waituntilterminated

[UninstallRun]
; Always, also when the task was not chosen: Preferences can register the types as well.
Filename: "{app}\{#AppExeName}"; Parameters: "/unregister-filetypes"; RunOnceId: "UnregisterFileTypes"; Flags: runhidden skipifdoesntexist waituntilterminated
