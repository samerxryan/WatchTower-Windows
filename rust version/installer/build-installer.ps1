# Builds the WatchTower setup program (WatchTower-Setup-<version>.exe) into ..\dist.
#
# Requirements:
#   - Rust toolchain (the same one used for the app) and its build dependencies
#   - Inno Setup 6 (ISCC.exe). Install it with `winget install JRSoftware.InnoSetup`, or pass -Iscc <path>.
#     The installer script is kept compatible with Inno Setup 6.0.x and later.
#   - Internet access on the first run (to download Microsoft's official WebView2 bootstrapper into
#     installer\redist; it is cached there and can be committed or ignored by git as preferred).
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File installer\build-installer.ps1
#   powershell -ExecutionPolicy Bypass -File installer\build-installer.ps1 -Version 4.3.0 -SkipAppBuild
#
[CmdletBinding()]
param(
    [string]$Version = "4.3.0",
    [string]$Iscc = "",
    [switch]$SkipAppBuild,
    [switch]$SkipDownload
)

$ErrorActionPreference = 'Stop'

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$projectDir = (Resolve-Path (Join-Path $scriptDir '..')).Path
$repoDir = (Resolve-Path (Join-Path $projectDir '..')).Path
$distDir = Join-Path $repoDir 'dist'
$iss = Join-Path $scriptDir 'WatchTower.iss'

function Find-Iscc([string]$Explicit) {
    if ($Explicit) {
        if (Test-Path -LiteralPath $Explicit) { return (Resolve-Path -LiteralPath $Explicit).Path }
        throw "ISCC.exe was not found at '$Explicit'."
    }
    if ($env:ISCC -and (Test-Path -LiteralPath $env:ISCC)) { return $env:ISCC }
    $cmd = Get-Command iscc.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $candidates = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    )
    foreach ($c in $candidates) {
        if ($c -and (Test-Path -LiteralPath $c)) { return $c }
    }
    return $null
}

function Assert-MicrosoftSignature([string]$Path) {
    $sig = Get-AuthenticodeSignature -LiteralPath $Path
    if ($sig.Status -ne 'Valid' -or -not $sig.SignerCertificate -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
        throw "The WebView2 bootstrapper at '$Path' is not validly signed by Microsoft Corporation (status: $($sig.Status))."
    }
}

Write-Host '== WatchTower installer build ==' -ForegroundColor Cyan

# 1. Release build of the app (static CRT so the installed app has no extra runtime dependency).
if (-not $SkipAppBuild) {
    Write-Host '[1/4] cargo build --release (static CRT)...'
    Push-Location $projectDir
    try {
        $env:RUSTFLAGS = '-C target-feature=+crt-static'
        & cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed (exit code $LASTEXITCODE)." }
    } finally {
        Pop-Location
    }
} else {
    Write-Host '[1/4] Skipping app build (-SkipAppBuild).'
}

$appExe = Join-Path $projectDir 'target\release\WatchTower.exe'
if (-not (Test-Path -LiteralPath $appExe)) {
    throw "Release executable not found at '$appExe'. Build it first (cargo build --release)."
}

# 2. Make sure the bundled WebView2 bootstrapper is present and really came from Microsoft.
$redistDir = Join-Path $scriptDir 'redist'
$bootstrapper = Join-Path $redistDir 'MicrosoftEdgeWebView2Setup.exe'
if (-not (Test-Path -LiteralPath $bootstrapper)) {
    if ($SkipDownload) {
        throw "Missing '$bootstrapper' and -SkipDownload was given. Place Microsoft's official WebView2 bootstrapper there first."
    }
    Write-Host '[2/4] Downloading the official Microsoft Edge WebView2 bootstrapper...'
    New-Item -ItemType Directory -Force -Path $redistDir | Out-Null
    $tmp = "$bootstrapper.download"
    try {
        Invoke-WebRequest -Uri 'https://go.microsoft.com/fwlink/p/?LinkId=2124703' -OutFile $tmp -UseBasicParsing -TimeoutSec 180
        Assert-MicrosoftSignature $tmp
        Move-Item -LiteralPath $tmp -Destination $bootstrapper -Force
    } finally {
        if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }
    }
} else {
    Write-Host '[2/4] Verifying the bundled WebView2 bootstrapper signature...'
    try {
        Assert-MicrosoftSignature $bootstrapper
    } catch {
        throw "The WebView2 bootstrapper at '$bootstrapper' failed verification. Delete it and rerun this script. $($_.Exception.Message)"
    }
}

foreach ($required in @(
        $iss,
        (Join-Path $scriptDir 'wizard.bmp'),
        (Join-Path $scriptDir 'wizard-small.bmp'),
        (Join-Path $projectDir 'resources\WatchTower.ico'),
        (Join-Path $projectDir 'resources\WebView2Loader.dll'),
        (Join-Path $projectDir 'LICENSE')
    )) {
    if (-not (Test-Path -LiteralPath $required)) { throw "Required file missing: $required" }
}
# Accept the icon with either casing of its file name (resources\watchtower.ico on disk).
$issText = Get-Content -LiteralPath $iss -Raw
$iconMatch = [regex]::Match($issText, 'SetupIconFile=([^\r\n]+)')
if ($iconMatch.Success) {
    $iconPath = Join-Path $scriptDir ($iconMatch.Groups[1].Value.Trim() -replace '/', '\')
    if (-not (Test-Path -LiteralPath $iconPath)) { throw "Setup icon referenced by WatchTower.iss not found: $iconPath" }
}

# 3. Locate Inno Setup and compile the installer.
$isccPath = Find-Iscc $Iscc
if (-not $isccPath) {
    throw 'ISCC.exe (Inno Setup 6) was not found. Install it with "winget install JRSoftware.InnoSetup" or pass -Iscc <path to ISCC.exe>.'
}
Write-Host "[3/4] Compiling with $isccPath ..."
New-Item -ItemType Directory -Force -Path $distDir | Out-Null
& $isccPath "/DAppVersion=$Version" $iss
if ($LASTEXITCODE -ne 0) { throw "Inno Setup compilation failed (exit code $LASTEXITCODE)." }

$outExe = Join-Path $distDir "WatchTower-Setup-$Version.exe"
if (-not (Test-Path -LiteralPath $outExe)) { throw "Expected installer was not produced: $outExe" }

# 4. Checksums and summary.
$hash = (Get-FileHash -LiteralPath $outExe -Algorithm SHA256).Hash.ToLowerInvariant()
$sumFile = Join-Path $distDir 'SHA256SUMS.txt'
Set-Content -LiteralPath $sumFile -Value "$hash  WatchTower-Setup-$Version.exe" -Encoding Ascii

$sizeMb = [math]::Round((Get-Item -LiteralPath $outExe).Length / 1MB, 2)
Write-Host '[4/4] Done.' -ForegroundColor Green
Write-Host "  Installer: $outExe"
Write-Host "  Size:      $sizeMb MB"
Write-Host "  SHA256:    $hash"
Write-Host "  Checksum:  $sumFile"
