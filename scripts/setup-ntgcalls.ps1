$ErrorActionPreference = 'Stop'

$version = '4.0.0-beta07'
$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root '.ntgcalls\shared'
$dll = Join-Path $dest 'lib\ntgcalls.dll'

if (Test-Path $dll) {
    Write-Host "ntgcalls $version shared libraries are already present."
    exit 0
}

New-Item -ItemType Directory -Force -Path $dest | Out-Null
$zip = Join-Path $root '.ntgcalls\shared.zip'
$url = "https://github.com/pytgcalls/ntgcalls/releases/download/v$version/ntgcalls.windows-x86_64-shared_libs.zip"

Write-Host "Downloading ntgcalls $version shared libraries..."
Invoke-WebRequest -Uri $url -OutFile $zip
Expand-Archive -Path $zip -DestinationPath $dest -Force
Remove-Item $zip

if (-not (Test-Path $dll)) {
    throw "ntgcalls.dll was not extracted to $dll"
}

Write-Host "ntgcalls shared libraries installed in $dest."
