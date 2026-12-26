# WatchTower (Rust rebuild)

Native Windows desktop rebuild of WatchTower using the supplied logo and the reference UI assets.

![WatchTower loading screen](loading-screen.png)

## Stack
- Rust + `tao`/`wry` (WebView2)
- UI served from embedded assets (`sh://localhost/index.html`)
- Real backend modules for settings, PC info, telemetry, storage, benchmark, pcfit, profiles, monitoring, weekly/health, power control, optimizer, and debloat

## Branding
- App name: **WatchTower** (package `watchtower`, binary `WatchTower.exe`, window title `WatchTower`).
- Logo: supplied tower artwork. Rasterised into `assets/ui/img/logo.png` (512×512) and `logo-small.png` (96×96) for the loading screen, top-bar brand, tray/widget pages, About panel, update dialog, and favicons.
- Executable icon/version info: `resources/watchtower.ico` embedded by `build.rs` (ProductName/FileDescription/CompanyName `WatchTower`, version 4.3.0).
- Loading screen: `#boot` in `assets/ui/index.html` now shows the WatchTower logo, name, and blue progress bar.
- All old-name text references in the UI (including all i18n files), Rust sources, Cargo metadata, and docs were replaced with WatchTower naming.
- Data dir: `%APPDATA%\WatchTower` (override `WATCHTOWER_DATA`); autostart registry value `WatchTower`; settings export name `watchtower-settings.json`.

## Build / run (Windows)
```powershell
cd "rust version"
# Static CRT is required on this machine's GNU toolchain:
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo build --release
.\target\release\WatchTower.exe
```

`build.rs` copies `resources/WebView2Loader.dll` next to the built executable automatically, and embeds the icon/version resource (`windres` on GNU toolchains, `winres` on MSVC). Keep `WebView2Loader.dll` beside the exe if you move it. The binary is built as a GUI-subsystem executable, so launching `WatchTower.exe` opens only the app window (no console window); helper commands it spawns use `CREATE_NO_WINDOW`.

## Installer (setup.exe)
The Windows installer is built with Inno Setup 6 (script: `installer\WatchTower.iss`):

```powershell
cd "rust version"
powershell -ExecutionPolicy Bypass -File installer\build-installer.ps1
```

The script runs the static-CRT release build, downloads (once) and verifies Microsoft's official WebView2 bootstrapper into `installer\redist\`, compiles the installer, and writes:
- `..\dist\WatchTower-Setup-4.3.0.exe`
- `..\dist\SHA256SUMS.txt`

It finds `ISCC.exe` on `PATH` or in the standard Inno Setup 6 install locations, or accepts `-Iscc <path>`; `-SkipAppBuild` reuses an existing `target\release\WatchTower.exe`. The installer script stays compatible with Inno Setup 6.0.x and later (it was compiled and tested with Inno Setup 6.0.5).

What the installer does:
- Installs **for the current user by default** in `%LOCALAPPDATA%\Programs\WatchTower` with no administrator prompt; the first dialog also offers *Install for all users* (Program Files, one UAC prompt). `/CURRENTUSER`, `/ALLUSERS` and `/DIR=...` work for silent installs.
- Copies `WatchTower.exe`, `WebView2Loader.dll`, `LICENSE.txt`; adds a Start menu shortcut and an optional desktop shortcut; registers an uninstaller under *Settings > Apps* (files in `{app}\uninstall`).
- If Windows lacks the Microsoft Edge WebView2 Runtime, it runs the bundled official bootstrapper (`/silent /install`) only after Windows confirms it is signed by Microsoft. The bootstrapper itself needs internet access to download the runtime; when the runtime is already present, nothing is downloaded or run.
- Uses `resources\watchtower.ico` for Setup, the app and shortcuts, with branded wizard images (`installer\wizard.bmp`, `installer\wizard-small.bmp`).
- Offers 12 wizard languages (English, Spanish, Brazilian Portuguese, Italian, French, German, Dutch, Polish, Turkish, Japanese, Russian, Ukrainian), selected from the Windows display language.
- Upgrades in place (closes a running WatchTower before replacing files). Uninstalling removes the program, shortcuts, registry entry and the WebView2 cache in `%LOCALAPPDATA%\WatchTower\webview`; user settings in `%APPDATA%\WatchTower` are kept.
- Requires 64-bit Windows 10 (1809) or later.
- The setup executable is not code-signed, so Windows SmartScreen can show an "unrecognized app" warning on other machines until it is signed with a trusted code-signing certificate.

## Checks
```powershell
cargo fmt --all -- --check
cargo clippy --all-targets --all-features
cargo test
```

## Data
Uses `%APPDATA%\WatchTower` (or `WATCHTOWER_DATA` override) for:
- `settings.json`
- `pcinfo.json`
- `benchmarks.json`
- `storage/*.json`

WebView2's browser profile (cache, local storage) lives separately in `%LOCALAPPDATA%\WatchTower\webview`, so the app never writes next to its executable and works when installed under Program Files.

## Parity notes
This rebuild preserves the reference UI and implements real backends for settings, PC info, telemetry, storage, benchmark, pcfit, profiles, monitoring, health/weekly, power control, optimizer, debloat, privacy, backups, and parts of drivers/remover/updater. Privacy supports tracking changes with undo, permission records, network inspection, Defender/firewall status, startup review/toggles, and quick scan; identity trust and some protection details are unavailable. Drivers support PnP inventory/problem state, Windows Update search/install, backup export/restore, and device enable/remove; exact rollback, safe driver-store cleanup, and disconnected-device history are unavailable. Remover reads installed-program registry entries, provides details, opens install folders, exports inventory, and launches registered normal/quiet uninstallers. Forced removal, leftover scanning, and quarantine are unavailable. Backups reads and creates restore points, enables System Protection, and manages WatchTower optimizer/driver copies. Updater searches/installs Windows Updates and winget packages (when winget is installed), reads update history and Defender/version status, and supports winget pins; Store, dev-tool and runtime sources and some controls remain unavailable. Native taskbar progress and persistent resume tickets are supported; privileged scheduled-task resume is unavailable. Optimizer/debloat parity also has documented simplifications. Autopilot, hangar, and self-update remain unported. Tray/widget windows, notifications, and screen thumbnails are unavailable; capability reporting marks these surfaces accordingly. See the workspace root `FEATURES.md` and `TESTING.md` for details and verification results.
