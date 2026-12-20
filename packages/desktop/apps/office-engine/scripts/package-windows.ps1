# Builds the Office engine for Windows and packages it as the app downloads it:
#   <out>\OpenCode-Office-Engine-<version>-windows-<arch>.tar.zst
#   <out>\index.json   (local release index; each run adds or replaces its own target)
# The archive holds one folder, `OpenCode Office Engine`, containing `opencode-office-engine.exe`.
#
#   pwsh apps/office-engine/scripts/package-windows.ps1 [-Arch x64|arm64] [-Out <dir>] [-TargetDir <dir>] [-StageOnly] [-ArchiveOnly <stage>]
param(
  [ValidateSet('x64', 'arm64')][string]$Arch = 'x64',
  [string]$Out,
  [string]$TargetDir,
  [string]$Cargo = 'cargo',
  [switch]$SkipBuild,
  [switch]$StageOnly,
  [string]$ArchiveOnly
)
$ErrorActionPreference = 'Stop'
$Engine = Split-Path -Parent $PSScriptRoot
$Repo = Split-Path -Parent (Split-Path -Parent $Engine)
if (-not $TargetDir) {
  $TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Engine 'target' }
}
$TargetDir = [IO.Path]::GetFullPath($TargetDir)
if (-not $Out) { $Out = Join-Path $TargetDir 'package' }

$Triples = @{
  x64   = 'x86_64-pc-windows-msvc'
  arm64 = 'aarch64-pc-windows-msvc'
}
$Triple = $Triples[$Arch]

$installer = Get-Content -Raw (Join-Path $Repo 'features\office\src\engine\installer.rs')
$Revision = [regex]::Match($installer, 'pub const OFFICE_ENGINE_REVISION: u32 = (\d+);').Groups[1].Value
if (-not $Revision) { throw 'OFFICE_ENGINE_REVISION not found in features/office/src/engine/installer.rs' }
$lock = Get-Content -Raw (Join-Path $Engine 'Cargo.lock')
$BoVer = [regex]::Match($lock, 'name = "betteroffice-opc"\r?\nversion = "([^"]+)"').Groups[1].Value
if (-not $BoVer) { throw 'betteroffice-opc version not found in apps/office-engine/Cargo.lock' }
$Version = "$BoVer.$Revision"
$ReleaseVersion = "$BoVer-$Revision"
$Bundle = 'OpenCode Office Engine'

if (-not $ArchiveOnly) {
  if (-not $SkipBuild) {
    Write-Host "Building opencode-office-engine $Version ($Triple)"
    $cargoArgs = @('build', '--release', '--locked', '--manifest-path', (Join-Path $Engine 'Cargo.toml'), '--target', $Triple, '--target-dir', $TargetDir)
    $oldFlags = $env:RUSTFLAGS
    $oldVer = $env:OPENCODE_OFFICE_ENGINE_VERSION
    $env:RUSTFLAGS = '-C target-feature=+crt-static -C link-arg=/NODEFAULTLIB:libucrt.lib -C link-arg=/DEFAULTLIB:ucrt.lib'
    $env:OPENCODE_OFFICE_ENGINE_VERSION = $Version
    try {
      if ($Cargo -like '*.ps1') { & pwsh -NoProfile $Cargo @cargoArgs } else { & $Cargo @cargoArgs }
    } finally {
      $env:RUSTFLAGS = $oldFlags
      $env:OPENCODE_OFFICE_ENGINE_VERSION = $oldVer
    }
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
  }
  $exe = Join-Path $TargetDir "$Triple\release\opencode-office-engine.exe"
  if (-not (Test-Path -LiteralPath $exe)) { throw "Missing built executable: $exe" }
  $stage = Join-Path $Out "stage-$Arch"
  $app = Join-Path $stage $Bundle
  if (Test-Path -LiteralPath $stage) { Remove-Item -Recurse -Force -LiteralPath $stage }
  New-Item -ItemType Directory -Force -Path $app | Out-Null
  Copy-Item -LiteralPath $exe -Destination (Join-Path $app 'opencode-office-engine.exe')
  if ($StageOnly) {
    Write-Host "Staged Windows $Arch office engine at $app"
    return
  }
  $ArchiveOnly = $stage
}

New-Item -ItemType Directory -Force -Path $Out | Out-Null
$name = "OpenCode-Office-Engine-$Version-windows-$Arch.tar.zst"
$zst = Join-Path $Out $name
if (Test-Path -LiteralPath $zst) { Remove-Item -Force -LiteralPath $zst }
& "$env:SystemRoot\System32\tar.exe" --format ustar --zstd --options 'zstd:compression-level=19' -cf $zst -C $ArchiveOnly "$Bundle/opencode-office-engine.exe"
if ($LASTEXITCODE -ne 0) { throw "Failed to archive $name" }
$size = (Get-Item -LiteralPath $zst).Length
$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $zst).Hash.ToLower()

$indexPath = Join-Path $Out 'index.json'
$targets = @{}
if (Test-Path -LiteralPath $indexPath) {
  $existing = Get-Content -Raw -LiteralPath $indexPath | ConvertFrom-Json
  if ($existing.release.version -eq $ReleaseVersion -and $existing.release.targets) {
    $existing.release.targets.PSObject.Properties | ForEach-Object { $targets[$_.Name] = $_.Value }
  }
}
$targets["windows-$Arch"] = @{ url = $name; size = $size; sha256 = $sha }
@{ release = @{ version = $ReleaseVersion; targets = $targets } } | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8NoBOM -LiteralPath $indexPath
Write-Host "Packaged $name ($size bytes, sha256 $sha)"
