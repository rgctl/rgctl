# rgctl PowerShell installer - download the latest GitHub Release binary.
# Usage: irm https://rgctl.io/install.ps1 | iex
# Override install dir: $env:RGCTL_INSTALL_DIR = 'C:\bin'; irm https://rgctl.io/install.ps1 | iex
$ErrorActionPreference = 'Stop'

$repo = if ($env:RGCTL_REPO) { $env:RGCTL_REPO } else { 'rgctl/rgctl' }
$installDir = if ($env:RGCTL_INSTALL_DIR) {
  $env:RGCTL_INSTALL_DIR
} else {
  Join-Path $env:LOCALAPPDATA 'rgctl\bin'
}
$api = "https://api.github.com/repos/$repo/releases/latest"

switch ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture) {
  'X64' { $target = 'x86_64-pc-windows-msvc' }
  'Arm64' { $target = 'aarch64-pc-windows-msvc' }
  default { throw "Unsupported Windows architecture: $([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture)" }
}

$release = Invoke-RestMethod -Headers @{ Accept = 'application/vnd.github+json' } -Uri $api
$assets = @($release.assets | Where-Object { $_.name -like "*-$target.zip" })
if ($assets.Count -ne 1) {
  throw "Could not find exactly one release asset for $target at $api"
}

$tempDir = Join-Path ([System.IO.Path]::GetTempPath()) "rgctl-$([guid]::NewGuid())"
$archive = Join-Path $tempDir 'rgctl.zip'
try {
  New-Item -ItemType Directory -Force -Path $tempDir | Out-Null
  Write-Output "Downloading $($assets[0].browser_download_url)"
  Invoke-WebRequest -Uri $assets[0].browser_download_url -OutFile $archive
  Expand-Archive -LiteralPath $archive -DestinationPath $tempDir

  $binary = Join-Path $tempDir 'rgctl.exe'
  if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
    throw 'Release archive did not contain rgctl.exe'
  }

  New-Item -ItemType Directory -Force -Path $installDir | Out-Null
  Copy-Item -LiteralPath $binary -Destination (Join-Path $installDir 'rgctl.exe') -Force
  Get-ChildItem -LiteralPath $tempDir -Filter '*.dll' -File | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination $installDir -Force
  }
} finally {
  if (Test-Path -LiteralPath $tempDir) {
    Remove-Item -LiteralPath $tempDir -Recurse -Force
  }
}

$installedBinary = Join-Path $installDir 'rgctl.exe'
& $installedBinary --version
Write-Output "Installed $installedBinary"
if (-not (($env:Path -split ';') -contains $installDir)) {
  Write-Output "Add to PATH: `$env:Path += ';$installDir'"
}
