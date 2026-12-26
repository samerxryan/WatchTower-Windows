<div align="center">
  <img src="docs/images/logo.png" alt="WatchTower logo" width="280" />

  # WatchTower

  **The control center for your Windows PC.**

  A native **Rust + WebView2** desktop app for monitoring, benchmarking, cleaning, and maintaining Windows —
  one dark, fast, focused workspace instead of a dozen scattered utilities.

  <p>
    <a href="https://github.com/samerxryan/WatchTower-Windows"><img alt="GitHub: samerxryan/WatchTower-Windows" src="https://img.shields.io/badge/GitHub-WatchTower--Windows-181717?style=for-the-badge&logo=github&logoColor=white"></a>
    <img alt="Version 4.3.0 KOSMOS" src="https://img.shields.io/badge/version-4.3.0%20KOSMOS-2f81f7?style=for-the-badge">
    <img alt="Windows 10 and 11 x64" src="https://img.shields.io/badge/Windows-10%20%7C%2011%20x64-0078D4?style=for-the-badge&logo=windows11&logoColor=white">
    <img alt="Built with Rust and WebView2" src="https://img.shields.io/badge/Rust-WebView2-000000?style=for-the-badge&logo=rust&logoColor=white">
    <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-3da639?style=for-the-badge"></a>
  </p>

  <p>
    <a href="#download"><strong>Download</strong></a> &nbsp;·&nbsp;
    <a href="#screenshots"><strong>Screenshots</strong></a> &nbsp;·&nbsp;
    <a href="#features"><strong>Features</strong></a> &nbsp;·&nbsp;
    <a href="#technologies"><strong>Technologies</strong></a> &nbsp;·&nbsp;
    <a href="#architecture"><strong>Architecture</strong></a> &nbsp;·&nbsp;
    <a href="#build-from-source"><strong>Build from source</strong></a>
  </p>
</div>

![WatchTower dashboard — hardware overview, live telemetry, system health and quick actions](docs/images/dashboard.png)

## What is WatchTower?

**WatchTower** is a Windows desktop control center. It puts the health, performance, storage, apps, drivers and privacy of a PC into one cohesive interface: a dark, frameless window with a dashboard, a live monitor, testing tools and maintenance workflows.

This repository contains **WatchTower 4.3.0 (KOSMOS)**, a ground-up rebuild in **Rust** with a **WebView2** front end. The UI assets are embedded directly in the executable and served over a private `sh://` protocol; the real work is done by a multithreaded Rust backend that talks to Windows through Win32 APIs, PowerShell/CIM, Windows Update, winget and native tools. There is no Electron bundle, no Node.js runtime to install, no local web server, and no account to create.

- **Native Windows executable** — `WatchTower.exe` is a GUI-subsystem binary with the WatchTower icon and version resources embedded.
- **Real data, honest gaps** — actions the backend cannot perform return an explicit error instead of showing invented numbers.
- **Lightweight footprint** — uses the WebView2 Runtime already present on modern Windows instead of shipping its own browser engine.
- **Guided installer** — per-user by default (no admin prompt), optional all-users install, 12-language wizard, WebView2 Runtime check and a clean uninstaller.

## Screenshots

<table>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/images/live-monitor.png"><img src="docs/images/live-monitor.png" alt="WatchTower Live Monitor" width="100%"></a>
      <br>
      <sub><strong>Live Monitor</strong> — real-time CPU, GPU, memory, disk and network graphs with processes, DNS tools and battery report.</sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/images/device-tester.png"><img src="docs/images/device-tester.png" alt="WatchTower Device Tester" width="100%"></a>
      <br>
      <sub><strong>Device Tester</strong> — check keyboard ghosting and missing keys, screen, speakers, microphone, camera, mouse and controller locally.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/images/benchmark.png"><img src="docs/images/benchmark.png" alt="WatchTower Benchmark Testing" width="100%"></a>
      <br>
      <sub><strong>Benchmark Testing</strong> — measure CPU, memory, disk, network and WebGL graphics, run stress tests and keep a history of results.</sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/images/program-updater.png"><img src="docs/images/program-updater.png" alt="WatchTower Program Updater" width="100%"></a>
      <br>
      <sub><strong>Program Updater</strong> — one queue for Windows Update and winget packages, with pending counts, selection and update-all.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/images/driver-updater.png"><img src="docs/images/driver-updater.png" alt="WatchTower Driver Updater" width="100%"></a>
      <br>
      <sub><strong>Driver Updater</strong> — installed drivers, problem devices, Windows Update driver updates, backup/restore and history.</sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/images/program-remover.png"><img src="docs/images/program-remover.png" alt="WatchTower Program Remover" width="100%"></a>
      <br>
      <sub><strong>Program Remover</strong> — installed-app inventory with search, filters, details, batch selection, restore point and uninstall.</sub>
    </td>
  </tr>
</table>

## Features

### Dashboard and monitoring

- **Dashboard** — PC identity and hardware summary, a component mosaic (processor, graphics, memory, storage, display, audio, network, battery), live “right now” stats, “to review” cards and system-health shortcuts.
- **Live Monitor** — dedicated **Overview, Processor, Graphics, Memory, Disks, Network, Battery, Processes** and **Health** views. Pause sampling, switch to compact mode, inspect or end processes, open process locations, test/change DNS resolvers with undo, and generate the Windows battery report.
- **System health** — records a daily diary of free space on fixed drives and System-log errors/criticals, builds 30-day and 1-year summaries, raises alerts you can acknowledge, and keeps the data entirely on your PC.
- **Weekly report** — a periodic digest of real activity WatchTower logged (space cleaned, apps/drivers updated, programs removed, problems fixed). A week with nothing to report produces no report.
- **PCFit and profiles** — hardware capability assessment plus **Normal**, **Gaming** and **Quiet** profiles that switch power plans, Game Mode and other settings, remember what they changed, and restore it on switch-back or after a crash.

### Testing and benchmarks

- **Device Tester** — local checks for **Keyboard** (ghosting, missing keys, layout presets, language, keystroke stats), **Screen**, **Speakers**, **Microphone**, **Camera**, **Mouse** and **Controller**. Tests do not change anything on the PC.
- **Benchmark Testing** — real single- and multi-threaded **CPU** SHA-256 + zlib workloads, **Memory** benchmarks, unbuffered **Disk** read/write tests, **Network** download/upload/latency via Cloudflare’s speed endpoint, **WebGL graphics** tests in the UI and a multi-threaded **stress test**. Results feed the **WatchTower Score** and a saved history you can revisit or clear.

### Storage analyzer

- **Real folder-walk scans** — per-folder sizes, category breakdown, largest folders and files, with progress and cancellation.
- **Snapshots and compare** — save scan snapshots and compare them to see what grew or shrank.
- **Duplicate finder** — locate duplicate files by content.
- **Recycle Bin workflow** — reveal items in Explorer, send selected items to the Recycle Bin, and restore items WatchTower moved there. Protected system paths are blocked from deletion.

### Apps, drivers and updates

- **Program Updater** — scans **Windows Update** and **winget** packages (when winget is installed), shows pending updates, lets you select items into a queue, install them, update all, pin/unpin winget packages, check update history and see Defender/OS state.
- **Driver Updater** — lists signed drivers and devices, finds problem devices, searches and installs driver updates from **Windows Update**, exports third-party driver backups and restores them, enables/disables/removes devices, and keeps a history.
- **Program Remover** — reads installed programs from both registry hives and 32/64-bit views, with **All / Recent / Large / Store / System** filters and tabs for programs, batch actions and history. Inspect details, open the install folder, export the list, create a restore point, and launch the app’s registered normal or quiet uninstaller.

### Optimization, privacy and recovery

- **Super Optimizer** — disk cleanup scan/clean, startup-app review and toggles, Windows services presets with undo, registry scan/fix with backup and undo, repair tasks, restore-point creation, boot information and performance/background plans.
- **Debloat** — catalogue of preinstalled Windows apps with Appx removal/reinstall, reversible clutter/ads “tweaks” for Windows settings, undo-all and change history.
- **Privacy and Security** — reversible tracking/privacy registry tweaks with a per-user undo record, app-permission views from Windows’ Consent Store, Defender and firewall status, network listeners/connections and hosts entries, startup review with reversible toggles, and Defender quick scan.
- **Backups** — reads Windows System Protection and restore-point state, creates restore points, enables System Protection and adjusts its storage limit, verifies and manages WatchTower-owned backup copies through the Recycle Bin.
- **Power tools** — schedule shutdown, restart or sleep with a visible countdown, postpone, cancel, act now or dismiss, plus a “restart needed” notice. Scheduled actions never force-close your programs.
- **Data tools** — autostart toggle, native taskbar progress, relaunch as administrator, zoom control, settings export/import/reset, and atomic JSON persistence.

### Interface and languages

- Frameless 1600×960 window (minimum 1024×576) with a custom top bar and bottom navigation, built-in search (“Search for a tool or action”, `Ctrl K`), loading screen with WatchTower branding, and embedded sounds/visual effects.
- **10 app UI languages**: English, Spanish, French, Italian, Japanese, Portuguese, Russian, Ukrainian, Vietnamese and Simplified Chinese.
- **12 installer wizard languages**: English, Spanish, Brazilian Portuguese, Italian, French, German, Dutch, Polish, Turkish, Japanese, Russian and Ukrainian.

## Technologies

| Layer | What WatchTower uses |
|---|---|
| **Language** | Rust (edition 2021), HTML, CSS, vanilla JavaScript |
| **Desktop shell** | [`tao`](https://crates.io/crates/tao) `0.38` event loop/window + [`wry`](https://crates.io/crates/wry) `0.58` WebView2 bindings |
| **Rendering** | Microsoft Edge **WebView2 Runtime** (system-provided; Evergreen bootstrapper bundled with the installer) |
| **UI delivery** | Static assets embedded into the `.exe` with `include_dir` and served over the custom `sh://localhost` protocol |
| **Windows integration** | `windows-sys` `0.59` (Win32 Shell, Registry, COM, DWM, Taskbar, GDI, IP Helper, power, processes), `winreg` `0.55`, PowerShell/CIM, Windows Update COM, `winget`, `nvidia-smi`, `curl.exe` |
| **Data and system info** | `serde` / `serde_json`, `sysinfo` `0.33`, `chrono`, `rfd` native file dialogs, atomic JSON writes |
| **Benchmarks and encoding** | `sha2`, `blake2`, `flate2`, `base64` |
| **Packaging** | `build.rs` resource embedding (`windres` on GNU, `winres` on MSVC), static CRT release build, **Inno Setup 6**, PowerShell build script |
| **Quality checks** | `cargo fmt`, `cargo clippy`, 81 inline Rust unit tests (`cargo test`), launch smoke tests and installer install/uninstall tests |

The release binary is built with `opt-level = 3`, thin LTO, one codegen unit, stripped symbols and `+crt-static`, so `WatchTower.exe` plus `WebView2Loader.dll` is all the app itself needs on Windows.

## Architecture

WatchTower keeps the original UI contract — `window.pywebview.api` calls and `SH.*` browser events — while replacing the backend with native Rust. The UI stays declarative and event-driven; every privileged or slow operation goes through a small, explicit bridge into the engine.

```mermaid
flowchart TB
    subgraph UI["UI layer — embedded in WatchTower.exe"]
        direction TB
        PAGE["index.html + CSS + JS modules<br/>10 UI languages"]
        API["window.pywebview.api proxy"]
        PAGE -->|"api.method(...)"| API
        API -->|"reply / SH events"| PAGE
    end

    subgraph SHELL["Rust application shell — src/"]
        direction TB
        BRIDGE["bridge.rs<br/>IPC request / reply codec"]
        MAIN["main.rs<br/>tao event loop + window + API dispatch"]
        ASSETS["assets.rs<br/>sh:// custom protocol"]
        JOBS["jobs.rs<br/>background jobs + cancellation"]
        TELE["telemetry.rs<br/>live sampler thread"]
        DATA["settings.rs + win.rs<br/>atomic JSON storage + Win32 helpers"]
        BRIDGE --> MAIN
        MAIN --> JOBS
    end

    subgraph ENGINE["Engine layer — src/engine/"]
        direction LR
        SYS["system · pc_info · pcfit"]
        MON["monitor · health · weekly"]
        PERF["benchmark · storage"]
        OPT["optimizer · debloat"]
        SEC["privacy · backups · profiles · powerctl"]
        MAN["drivers · remover · updater"]
    end

    subgraph OS["Windows"]
        WIN32["Win32 APIs<br/>Registry · COM · DWM · Taskbar · IP Helper"]
        TOOLS["PowerShell / CIM<br/>Windows Update · winget · nvidia-smi · curl"]
    end

    PAGE -->|"GET sh://localhost/*"| ASSETS
    API -->|"IPC JSON call"| BRIDGE
    MAIN --> ENGINE
    JOBS -->|"SH.emit('job', ...)"| PAGE
    TELE -->|"SH.tele.push(...)"| PAGE
    ENGINE --> WIN32
    ENGINE --> TOOLS
    DATA --> WIN32
```

### Request lifecycle

1. **UI → bridge** — `api.engine("storage", "scan", [...])` is turned by the injected init script into an IPC JSON message `{type: "call", id, method, args}`.
2. **Fast calls** (settings, window actions, small registry reads) are answered immediately on the event loop.
3. **Slow calls** (`engine`, `pc_info_fresh`) run on worker threads, so the window keeps painting and replying while the backend works.
4. **Jobs** (`engine_job`) run through `jobs.rs`, stream progress/end events to the page as `SH.emit('job', ...)`, and support cancellation. The UI also gets native taskbar progress.
5. **Telemetry** is sampled on a dedicated thread and pushed as `SH.tele.push(...)` (CPU, memory, disks, network, battery, uptime, latency, plus GPU data when `nvidia-smi` or Windows GPU counters provide it). Values Windows does not expose are sent as `null` and rendered as `-`.
6. **Assets** never touch the disk at runtime: `wry` routes `sh://localhost/*` to `assets.rs`, which serves the embedded files with MIME and path sanitization.

### Project structure

```text
WatchTower/
├── README.md                     ← this page
├── LICENSE                       ← GNU GPL v3.0
├── docs/images/                  ← logo and screenshots used here
├── dist/
│   ├── WatchTower-Setup-4.3.0.exe
│   └── SHA256SUMS.txt
└── rust version/                 ← the Rust project
    ├── Cargo.toml / Cargo.lock
    ├── build.rs                  ← embeds icon/version info, copies WebView2Loader.dll
    ├── src/
    │   ├── main.rs               ← bootstrap, window/event loop, API dispatch
    │   ├── bridge.rs             ← JS init script and IPC encoding
    │   ├── assets.rs             ← embedded UI + sh:// protocol
    │   ├── jobs.rs               ← worker jobs, progress, cancellation
    │   ├── settings.rs           ← %APPDATA%\WatchTower persistence
    │   ├── pc_info.rs            ← hardware inventory, health, displays
    │   ├── telemetry.rs          ← live sampler
    │   ├── win.rs                ← Win32 helpers
    │   └── engine/               ← real backend modules
    │       ├── storage.rs · benchmark.rs · monitor.rs
    │       ├── optimizer.rs · debloat.rs · privacy.rs
    │       ├── drivers.rs · remover.rs · updater.rs
    │       ├── backups.rs · profiles.rs · powerctl.rs
    │       └── health.rs · weekly.rs · pcfit.rs · system.rs · lhm.rs · tr.rs · util.rs
    ├── assets/ui/                ← HTML/CSS/JS modules, i18n, fonts, images, sounds
    ├── resources/                ← watchtower.ico, WebView2Loader.dll
    └── installer/                ← Inno Setup script, wizard art, build script, WebView2 bootstrapper
```

### Data and storage

| Location | Contents |
|---|---|
| `%APPDATA%\WatchTower` (override with `WATCHTOWER_DATA`) | `settings.json`, cached `pcinfo.json`, `benchmarks.json`, `storage/*.json` snapshots, plus health, weekly, power, profile, privacy-undo, debloat and backup state |
| `%LOCALAPPDATA%\WatchTower\webview` | WebView2 browser profile and cache — kept outside the install folder so Program Files installs work for standard users |
| `%LOCALAPPDATA%\Programs\WatchTower` | Default per-user install folder |
| Registry | Autostart value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` and standard uninstall entry (`HKCU` per-user or `HKLM` all-users) |

Uninstalling removes the program, shortcuts, uninstall entry and WebView2 cache but keeps `%APPDATA%\WatchTower` so settings survive a reinstall.

## Download

<p align="center">
  <a href="https://github.com/samerxryan/WatchTower-Windows/raw/main/dist/WatchTower-Setup-4.3.0.exe">
    <img src="https://img.shields.io/badge/Download-WatchTower%20Setup%204.3.0-2f81f7?style=for-the-badge&logo=windows&logoColor=white" alt="Download WatchTower Setup 4.3.0">
  </a>
  <a href="dist/SHA256SUMS.txt">
    <img src="https://img.shields.io/badge/Checksums-SHA256-6e7681?style=for-the-badge" alt="SHA-256 checksums">
  </a>
</p>

| | |
|---|---|
| **Installer** | [`dist/WatchTower-Setup-4.3.0.exe`](dist/WatchTower-Setup-4.3.0.exe) — 7,145,340 bytes (6.81 MB) |
| **Version** | 4.3.0 “KOSMOS” |
| **Requires** | 64-bit Windows 10 (1809 or newer) or Windows 11; Microsoft Edge WebView2 Runtime (installed automatically if missing) |
| **Default install** | Current user, no admin prompt: `%LOCALAPPDATA%\Programs\WatchTower` |
| **Optional** | All-users install to Program Files (one UAC prompt), desktop shortcut, 12-language wizard chosen from the Windows display language |

**SHA-256**

```text
4c16130af87e551f7e81f05e8703500c0dc800066c3f17e33f5c4f70812cbc09  WatchTower-Setup-4.3.0.exe
```

Verify the download in PowerShell before running it:

```powershell
Get-FileHash .\WatchTower-Setup-4.3.0.exe -Algorithm SHA256
```

### Install steps

1. Run `WatchTower-Setup-4.3.0.exe`.
2. Choose **Install for me only** (default, no administrator prompt) or **Install for all users** (Program Files, UAC prompt).
3. Complete the wizard. The installer places `WatchTower.exe`, `WebView2Loader.dll` and `LICENSE.txt`, adds a Start-menu shortcut (plus an optional desktop shortcut), registers an uninstaller under **Settings → Apps**, and checks for the WebView2 Runtime.
4. If the runtime is missing, Setup runs Microsoft’s official Evergreen Bootstrapper (`/silent /install`) after verifying its Authenticode signature is valid and signed by Microsoft. The bootstrapper needs internet access; if the runtime is already present, nothing is downloaded or run.
5. Launch **WatchTower** from the Start menu, desktop or the final wizard page.

Upgrades close a running WatchTower before replacing files. Uninstall from **Settings → Apps → WatchTower**; running the uninstaller closes WatchTower automatically.

> [!NOTE]
> The Setup executable is **not code-signed yet**, so Windows SmartScreen may show *“Windows protected your PC”* on other machines. Verify the SHA-256 above, then choose **More info → Run anyway** if you trust this repository. You can also run `WatchTower.exe` directly from `rust version\target\release\` after building from source.

## Build from source

### Prerequisites

- 64-bit Windows 10 (1809+) or Windows 11.
- A Rust toolchain (tested with `rustc 1.100.1` / `cargo 1.100.1`; the reference build uses the `x86_64-pc-windows-gnu` host).
- Microsoft Edge WebView2 Runtime to run the app.
- [Inno Setup 6](https://jrsoftware.org/isinfo.php) only if you want to build the installer.
- PowerShell 5.1+ and internet access only if the installer build needs to fetch the official WebView2 bootstrapper or a benchmark uses the Cloudflare speed endpoint.

### Run the app

```powershell
git clone https://github.com/samerxryan/WatchTower-Windows.git
cd WatchTower-Windows\rust version

$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --release
.\target\release\WatchTower.exe
```

- `build.rs` copies `resources\WebView2Loader.dll` beside the built executable and embeds the WatchTower icon and version info. Keep `WebView2Loader.dll` next to `WatchTower.exe` if you copy the binary elsewhere.
- The release executable is a **GUI-subsystem** binary: launching it opens only the app window, never a console. Helper processes it spawns (`cmd`, `nvidia-smi`, `curl`) use `CREATE_NO_WINDOW`.
- `+crt-static` links the C runtime statically. It is required on the GNU toolchain used for the reference build and keeps the app free of external CRT DLLs.

### Build the installer

```powershell
cd "rust version"
powershell -ExecutionPolicy Bypass -File installer\build-installer.ps1
```

`build-installer.ps1` runs the static-CRT release build, downloads the official WebView2 Evergreen Bootstrapper into `installer\redist\` if it is missing (and verifies Microsoft’s Authenticode signature), compiles `installer\WatchTower.iss` with Inno Setup 6, and writes:

- `dist\WatchTower-Setup-4.3.0.exe`
- `dist\SHA256SUMS.txt`

Useful options: `-Iscc <path-to-ISCC.exe>` when Inno Setup is not on `PATH`, `-SkipAppBuild` to reuse an existing `target\release\WatchTower.exe`, `-SkipDownload` to forbid network access, and `-Version <x.y.z>` to stamp a different version. The script is compatible with Inno Setup 6.0.x and newer.

### Checks

```powershell
cd "rust version"
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo fmt --all -- --check
cargo clippy --all-targets --all-features
cargo test
cargo build --release
```

The last verification passed `cargo fmt --check`, `cargo clippy` (exit 0 with warnings), 81 unit tests, the optimized release build, a launch smoke test and silent install/launch/uninstall tests of the generated installer.

## Limitations and roadmap

WatchTower 4.3.0 implements real Windows integrations for its active modules, but some surfaces are intentionally not ported yet. When a capability is unavailable, WatchTower reports it rather than faking data.

- **Not implemented yet** — Autopilot, Hangar, in-app self-update, tray icon/panel, desktop widget, notifications, live screen thumbnails, always-admin mode and scheduled-task resume for privileged operations.
- **Program Remover** — forced removal, leftover scanning and quarantine are unavailable. Uninstall uses the program’s registered uninstaller, so apps without a working uninstall command may need to be removed through Windows Settings.
- **Driver Updater** — exact prior-version rollback, safe driver-store cleanup and disconnected-device history are unavailable.
- **Program Updater** — Microsoft Store apps, optional Windows components and developer/runtime update sources are unavailable; winget features require `winget` to be installed and available on `PATH`.
- **Privacy and Security** — app-identity trust/signature verification and some protection fields are unavailable; several advanced checks are read-only.
- **Hardware sensors** — CPU temperature, fan RPM, Wi-Fi signal strength and battery wear are not exposed through the APIs used here and show as `-`. GPU load/temperature/power appear when `nvidia-smi` or Windows GPU counters can provide them.
- **Windows permissions** — restore-point creation, System Protection changes, service/driver changes and some privacy fixes need an elevated (administrator) session. WatchTower can relaunch itself elevated on request.
- **Platform and signing** — 64-bit Windows 10 (1809+) / Windows 11 only. The Setup executable is unsigned until a trusted code-signing certificate is available, so SmartScreen may warn on other PCs.
- **Validation** — automated checks and installer tests pass on the development machine. System-level actions such as Windows Update installs, driver restores, registry tweaks and program uninstalls should be verified on a test machine or with a fresh restore point before relying on them.

## License

WatchTower is free software: you can redistribute it and/or modify it under the terms of the **GNU General Public License v3.0 or later** as published by the Free Software Foundation. See [LICENSE](LICENSE) for the full text.

This project is provided as-is, without warranty of any kind. Use system-level tools such as driver updates, registry changes, service tuning and program removal at your own discretion.
