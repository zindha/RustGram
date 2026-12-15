<#
.SYNOPSIS
    Builds RustGram in release mode and stages a portable distribution folder/zip.

.DESCRIPTION
    Produces dist\RustGram\ (and dist\RustGram-portable.zip) containing:
      - rustgram.exe
      - ntgcalls shared DLLs (next to the exe, required by the calls backend)
    Runtime requirements on the target machine:
      - FFmpeg/ffprobe on PATH (video/audio playback, editor trim, voice transcode)
      - Microsoft Edge WebView2 runtime (only for in-app mini apps; standard on Windows 11)

    An optional per-user MSI installer is built separately from this staged
    folder with scripts\build-msi.ps1 (WiX); see packaging\rustgram.wxs.

.PARAMETER SkipBuild
    Reuse an existing release build instead of invoking cargo.

.PARAMETER Jobs
    Parallel rustc jobs. Use 1 on low-memory machines (release builds are heavy).

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\package-portable.ps1
    powershell -ExecutionPolicy Bypass -File scripts\package-portable.ps1 -SkipBuild -Jobs 1
#>
param(
    [switch]$SkipBuild,
    [int]$Jobs = 0
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $root 'src-tauri\Cargo.toml'
$releaseExe = Join-Path $root 'src-tauri\target\release\rustgram.exe'
$dllSource = Join-Path $root '.ntgcalls\shared\lib'
$distDir = Join-Path $root 'dist\RustGram'
$zipPath = Join-Path $root 'dist\RustGram-portable.zip'

if (-not (Test-Path (Join-Path $dllSource 'ntgcalls.dll'))) {
    Write-Host 'ntgcalls shared libraries missing; running scripts\setup-ntgcalls.ps1...'
    & (Join-Path $PSScriptRoot 'setup-ntgcalls.ps1')
}

if (-not $SkipBuild) {
    if ($Jobs -le 0) {
        $Jobs = [Environment]::ProcessorCount
    }
    $env:CARGO_INCREMENTAL = '0'
    Write-Host "Building release binary with $Jobs job(s)..."
    & cargo build --release --manifest-path $manifest -j $Jobs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
}

if (-not (Test-Path $releaseExe)) {
    throw "Release executable not found at $releaseExe (build first or drop -SkipBuild)."
}

if (Test-Path $distDir) {
    Remove-Item -Recurse -Force $distDir
}
New-Item -ItemType Directory -Force -Path $distDir | Out-Null

Copy-Item $releaseExe (Join-Path $distDir 'rustgram.exe')
Get-ChildItem -Path $dllSource -Filter '*.dll' | ForEach-Object {
    Copy-Item $_.FullName (Join-Path $distDir $_.Name)
}

Write-Host 'Portable folder staged. Creating zip...'
if (Test-Path $zipPath) {
    Remove-Item -Force $zipPath
}
Compress-Archive -Path (Join-Path $distDir '*') -DestinationPath $zipPath

$exeSize = (Get-Item (Join-Path $distDir 'rustgram.exe')).Length / 1MB
$zipSize = (Get-Item $zipPath).Length / 1MB
Write-Host ''
Write-Host 'Done.'
Write-Host ("  Folder : $distDir (rustgram.exe {0:N1} MB)" -f $exeSize)
Write-Host ("  Archive: $zipPath ({0:N1} MB)" -f $zipSize)
Write-Host 'Target machines also need FFmpeg/ffprobe on PATH and (for mini apps) the WebView2 runtime.'
