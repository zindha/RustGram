<#
.SYNOPSIS
    Builds dist\RustGram.msi (per-user WiX installer) from the staged portable folder.

.DESCRIPTION
    Prerequisite: dist\RustGram\ staged by scripts\package-portable.ps1
    (release rustgram.exe + ntgcalls.dll). If the WiX command line tools are not
    on PATH, the latest WiX release is downloaded from GitHub and extracted
    administratively under %TEMP%\opencode\wix-out (no elevation required).

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\build-msi.ps1
#>
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$stageDir = Join-Path $root 'dist\RustGram'
$exeTree = $stageDir
$msiOut = Join-Path $root 'dist\RustGram.msi'
$wxs = Join-Path $root 'packaging\rustgram.wxs'

if (-not (Test-Path (Join-Path $stageDir 'rustgram.exe'))) {
    throw "Staged executable not found in $stageDir. Run scripts\package-portable.ps1 first."
}
if (-not (Test-Path (Join-Path $stageDir 'ntgcalls.dll'))) {
    throw "ntgcalls.dll missing in $stageDir. Run scripts\package-portable.ps1 first."
}

function Find-Wix {
    $cmd = Get-Command wix -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $candidate = Join-Path $env:TEMP 'opencode\wix-out\PFiles64\WiX Toolset v7.0\bin\wix.exe'
    if (Test-Path $candidate) { return $candidate }
    return $null
}

$wix = Find-Wix
if (-not $wix) {
    Write-Host 'WiX not found; downloading the latest release from GitHub...'
    $dest = Join-Path $env:TEMP 'opencode\wix'
    New-Item -ItemType Directory -Force -Path $dest | Out-Null
    $rel = Invoke-RestMethod -Uri 'https://api.github.com/repos/wixtoolset/wix/releases/latest' -Headers @{ 'User-Agent' = 'RustGram-packaging' }
    $asset = $rel.assets | Where-Object { $_.name -like '*x64*.zip' } | Select-Object -First 1
    if (-not $asset) { $asset = $rel.assets | Select-Object -First 1 }
    $zip = Join-Path $dest $asset.name
    Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $zip
    Expand-Archive -Path $zip -DestinationPath $dest -Force
    $msi = Join-Path $dest 'wix-cli-x64.msi'
    $out = Join-Path $env:TEMP 'opencode\wix-out'
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    $proc = Start-Process msiexec -ArgumentList @("/a", "`"$msi`"", "/qn", "TARGETDIR=`"$out`"") -Wait -PassThru
    if ($proc.ExitCode -ne 0) {
        throw "WiX administrative extraction failed with exit code $($proc.ExitCode)."
    }
    $wix = Find-Wix
    if (-not $wix) {
        throw 'wix.exe still not found after extraction; install WiX manually: https://wixtoolset.org/'
    }
}

Write-Host "Using WiX: $wix"
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $msiOut) | Out-Null
& $wix build -acceptEula wix7 $wxs -d "ExeTree=$exeTree" -o $msiOut
if ($LASTEXITCODE -ne 0) {
    throw "wix build failed with exit code $LASTEXITCODE"
}

$size = (Get-Item $msiOut).Length / 1MB
Write-Host ''
Write-Host ("Done: $msiOut ({0:N1} MB)" -f $size)
Write-Host 'Installs per-user to %LOCALAPPDATA%\Programs\RustGram. FFmpeg on PATH is still required.'
