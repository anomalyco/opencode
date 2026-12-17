# Builds the browser engine for Windows and packages it as the app downloads it:
#   -Component Combined (default):
#     <out>\OpenCode-Browser-Engine-<version>-windows-<arch>.tar.zst (target windows-<arch>)
#   -Component Cef:
#     <out>\OpenCode-Browser-CEF-<cef>-windows-<arch>.tar.zst (target windows-<arch>-cef;
#     libcef.dll, dxcompiler.dll, resources, locales — no Cargo build required)
#   -Component Wrapper:
#     <out>\OpenCode-Browser-Engine-Wrapper-<version>-windows-<arch>.tar.zst (target windows-<arch>-wrapper;
#     stack-patched bootstrap.exe as opencode-browser-engine.exe, chrome_elf.dll, and
#     opencode-browser-engine.dll so CEF's CheckDllCodeSigning leaf-cert thumbprint matches across all 3 PEs)
#
# Nothing here signs or publishes. With a publisher trust rule, every .exe and .dll in the stage
# folder is signed between a -StageOnly run and an -ArchiveOnly run.
param(
  [ValidateSet('x64', 'arm64')][string]$Arch = 'x64',
  [ValidateSet('Combined', 'Cef', 'Wrapper')][string]$Component = 'Combined',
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
  $TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } elseif ($env:GITHUB_ACTIONS -eq 'true') { 'C:\t' } else { Join-Path $Engine 'target' }
}
$TargetDir = [IO.Path]::GetFullPath($TargetDir)
if (-not $Out) { $Out = Join-Path $TargetDir 'package' }

# CEF archives: our own release (anomalyco/cef-builds) carries the proprietary codecs (H.264,
# AAC, HEVC) the official builds leave out, for every target including windows-arm64.
# CEF_DIST_BASE_URL overrides the release. Bump the pin with
# apps/browser-engine/scripts/bump-cef.sh <release-tag>; it verifies every archive's SHA-256 and
# updates these pins.
$CefDistBaseUrl = if ($env:CEF_DIST_BASE_URL) { $env:CEF_DIST_BASE_URL } else { 'https://github.com/anomalyco/cef-builds/releases/download/158.0.7+g8900448+chromium-158.0.8127.108' }
$Targets = @{
  x64   = @{ Platform = 'windows64'; Dir = 'cef_windows_x86_64'; Triple = 'x86_64-pc-windows-msvc'; Sha256 = 'c489f316efc1eab60e2d3c7b5af6b6431d1216581d21dfd0e54ff6e6248e32a7'; CefVersion = '158.0.7+g8900448+chromium-158.0.8127.108'; BaseUrl = $CefDistBaseUrl }
  arm64 = @{ Platform = 'windowsarm64'; Dir = 'cef_windows_aarch64'; Triple = 'aarch64-pc-windows-msvc'; Sha256 = '1ed0a123ae09c412bc4928e10ed6af93694dcd0a48099d6b7ba9214a3d73708e'; CefVersion = '158.0.7+g8900448+chromium-158.0.8127.108'; BaseUrl = $CefDistBaseUrl }
}
$T = $Targets[$Arch]
$CefBuild = $T.CefVersion.Split('+')[0]

$installer = Get-Content -Raw (Join-Path $Repo 'crates\browser-pane\src\installer.rs')
$Revision = [regex]::Match($installer, 'pub const ENGINE_REVISION: u32 = (\d+);').Groups[1].Value
if (-not $Revision) { throw 'ENGINE_REVISION not found in crates/browser-pane/src/installer.rs' }
$Version = "$CefBuild.$Revision"
$lock = Get-Content -Raw (Join-Path $Engine 'Cargo.lock')
if ($lock -notmatch "name = `"cef-dll-sys`"\r?\nversion = `"[^`"]+\+$([regex]::Escape($CefBuild))`"") {
  throw "Cargo.lock's cef-dll-sys isn't CEF ${CefBuild}: update the CEF version and the SHA-256s here with it."
}

$cefRuntimeFiles = @('libcef.dll', 'dxcompiler.dll', 'resources.pak', 'icudtl.dat', 'chrome_200_percent.pak', 'v8_context_snapshot.bin', 'chrome_100_percent.pak', 'CREDITS.html', 'LICENSE.txt')

function Patch-BootstrapStack([string]$EngineExe) {
  # Patch `bootstrap.exe`'s PE stack reserve from 1 MiB to 8 MiB before signing (#582).
  $editbin = (Get-Command editbin.exe -ErrorAction SilentlyContinue).Source
  if (-not $editbin) {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path -LiteralPath $vswhere) {
      $vs = (& $vswhere -latest -products * -property installationPath | Select-Object -First 1)
      if ($vs) {
        $cands = @(Get-ChildItem "$vs\VC\Tools\MSVC" -Recurse -Filter 'editbin.exe' -ErrorAction SilentlyContinue |
          Sort-Object FullName -Descending | Select-Object -ExpandProperty FullName)
        $hostPref = if ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq [Runtime.InteropServices.Architecture]::Arm64) {
          'Hostarm64\\arm64\\editbin\.exe$'
        } else {
          'Hostx64\\x64\\editbin\.exe$'
        }
        $editbin = ($cands | Where-Object { $_ -match $hostPref } | Select-Object -First 1)
        if (-not $editbin) { $editbin = ($cands | Where-Object { $_ -match 'Hostx64\\x64\\editbin\.exe$' } | Select-Object -First 1) }
        if (-not $editbin) { $editbin = ($cands | Select-Object -First 1) }
      }
    }
  }
  if (-not $editbin) { throw 'editbin.exe not found on PATH or in Visual Studio Build Tools.' }
  & $editbin /NOLOGO /STACK:8388608 $EngineExe
  if ($LASTEXITCODE -ne 0) { throw "editbin /STACK:8388608 failed on $EngineExe" }
  $peBytes = [IO.File]::ReadAllBytes($EngineExe)
  $peOff = [BitConverter]::ToInt32($peBytes, 0x3C)
  $optMagic = [BitConverter]::ToUInt16($peBytes, $peOff + 24)
  if ($optMagic -ne 0x20B) { throw "Unexpected PE optional header magic 0x$($optMagic.ToString('x')) in $EngineExe" }
  $stackReserve = [BitConverter]::ToUInt64($peBytes, $peOff + 24 + 72)
  if ($stackReserve -lt 8388608) { throw "Expected >= 8 MiB stack reserve on $EngineExe, got $stackReserve" }
}

if (-not $ArchiveOnly) {
# 1. CEF, laid out as cef-dll-sys expects it under CEF_PATH (<build>\<dir>, with archive.json).
$env:CEF_PATH = Join-Path $TargetDir 'cef'
$cefDir = Join-Path $env:CEF_PATH "$CefBuild\$($T.Dir)"
$archiveName = "cef_binary_$($T.CefVersion)_$($T.Platform)_minimal.tar.bz2"
# cef-dll-sys downloads Spotify's stock build of this CEF version into the same folder when a build
# runs without this script first. Its archive can carry the same filename as ours, so the SHA-256
# recorded in archive.json is what tells them apart; anything else has no codecs and must not be
# packaged in place of the pin.
$archiveJson = Join-Path $cefDir 'archive.json'
if (Test-Path $archiveJson) {
  $cached = $null
  try { $cached = Get-Content -Raw $archiveJson | ConvertFrom-Json } catch { }
  if (-not $cached -or "$($cached.sha256)" -ne $T.Sha256) {
    Write-Host "Replacing ${cefDir}: not the pinned codec build"
    Remove-Item -Recurse -Force $cefDir
  }
}
if (-not (Test-Path $archiveJson)) {
  $download = Join-Path $env:CEF_PATH $archiveName
  if (-not (Test-Path $download)) {
    New-Item -ItemType Directory -Force $env:CEF_PATH | Out-Null
    Write-Host "Downloading $archiveName"
    curl.exe -fL --retry 3 -o "$download.part" ($T.BaseUrl + '/' + [uri]::EscapeDataString($archiveName))
    if ($LASTEXITCODE -ne 0) { throw "couldn't download $archiveName" }
    Move-Item -Force "$download.part" $download
  }
  $sha = (Get-FileHash -Algorithm SHA256 $download).Hash.ToLower()
  if ($sha -ne $T.Sha256) { Remove-Item $download; throw "$archiveName has SHA-256 ${sha}, not the pinned $($T.Sha256)" }
  $unpack = Join-Path $env:CEF_PATH "unpack-$PID"
  New-Item -ItemType Directory -Force $unpack | Out-Null
  & "$env:SystemRoot\System32\tar.exe" -xf $download -C $unpack
  if ($LASTEXITCODE -ne 0) { throw "couldn't unpack $archiveName" }
  $root = Join-Path $unpack ($archiveName -replace '\.tar\.bz2$', '')
  Remove-Item -Recurse -Force $cefDir -ErrorAction SilentlyContinue
  New-Item -ItemType Directory -Force (Split-Path $cefDir) | Out-Null
  Move-Item (Join-Path $root 'Release') $cefDir
  Get-ChildItem (Join-Path $root 'Resources') | Move-Item -Destination $cefDir
  foreach ($name in 'CMakeLists.txt', 'cmake', 'include', 'libcef_dll', 'CREDITS.html', 'LICENSE.txt') { Move-Item (Join-Path $root $name) $cefDir }
  $sha1 = (Get-FileHash -Algorithm SHA1 $download).Hash.ToLower()
  @{ type = 'minimal'; name = $archiveName; sha1 = $sha1; sha256 = $sha } | ConvertTo-Json | Set-Content -Encoding utf8NoBOM (Join-Path $cefDir 'archive.json')
  Remove-Item -Recurse -Force $unpack
}

# 2. The engine client DLL (skipped for -Component Cef).
if ($Component -ne 'Cef' -and -not $SkipBuild) {
  Write-Host "Building opencode-browser-engine $Version ($($T.Triple))"
  $cargoArgs = @('build', '--release', '--locked', '--manifest-path', (Join-Path $Engine 'Cargo.toml'), '--lib', '--target', $T.Triple, '--target-dir', $TargetDir)
  $rustflags = $env:RUSTFLAGS
  $env:RUSTFLAGS = '-C target-feature=+crt-static -C link-arg=/NODEFAULTLIB:libucrt.lib -C link-arg=/DEFAULTLIB:ucrt.lib'
  try { if ($Cargo -like '*.ps1') { & pwsh -NoProfile $Cargo @cargoArgs } else { & $Cargo @cargoArgs } } finally { $env:RUSTFLAGS = $rustflags }
  if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
}
$bin = Join-Path $TargetDir "$($T.Triple)\release"

# 3. Stage the requested component under `OpenCode Browser Engine`.
$stageName = switch ($Component) {
  'Combined' { "stage-$Arch" }
  'Cef'      { "stage-cef-$Arch" }
  'Wrapper'  { "stage-wrapper-$Arch" }
}
$stage = Join-Path $Out $stageName
$app = Join-Path $stage 'OpenCode Browser Engine'
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $app | Out-Null

$locales = @()
if ($Component -ne 'Wrapper') {
  New-Item -ItemType Directory -Force (Join-Path $app 'locales') | Out-Null
  $appLocales = (Get-Content -Raw (Join-Path $Repo 'crates\opencode-i18n\locales\locales.json') | ConvertFrom-Json).locales.id
  $alias = @{ en = 'en-US'; zh = 'zh-CN'; zht = 'zh-TW'; no = 'nb' }
  $locales = @($appLocales | ForEach-Object { if ($alias[$_]) { $alias[$_] } else { $_ } } |
    Where-Object { Test-Path (Join-Path $cefDir "locales\$_.pak") } | Sort-Object -Unique)
  foreach ($f in $cefRuntimeFiles) { Copy-Item (Join-Path $cefDir $f) $app }
  foreach ($l in $locales) { Copy-Item (Join-Path $cefDir "locales\$l.pak") (Join-Path $app 'locales') }
}
if ($Component -ne 'Cef') {
  # CEF's CheckDllCodeSigning requires exact leaf-cert SHA-1 thumbprint equality across
  # opencode-browser-engine.exe (bootstrap.exe), chrome_elf.dll, and opencode-browser-engine.dll,
  # so all three are packaged and signed together in Wrapper (and Combined).
  $engineExe = Join-Path $app 'opencode-browser-engine.exe'
  Copy-Item (Join-Path $cefDir 'bootstrap.exe') $engineExe
  Patch-BootstrapStack $engineExe
  Copy-Item (Join-Path $cefDir 'chrome_elf.dll') $app
  Copy-Item (Join-Path $bin 'opencode_browser_engine.dll') (Join-Path $app 'opencode-browser-engine.dll')
}

$entries = switch ($Component) {
  'Combined' { @($cefRuntimeFiles + @('chrome_elf.dll', 'opencode-browser-engine.exe', 'opencode-browser-engine.dll') + ($locales | ForEach-Object { "locales/$_.pak" })) }
  'Cef'      { @($cefRuntimeFiles + ($locales | ForEach-Object { "locales/$_.pak" })) }
  'Wrapper'  { @('opencode-browser-engine.exe', 'chrome_elf.dll', 'opencode-browser-engine.dll') }
}
$entries = @($entries | ForEach-Object { "OpenCode Browser Engine/$_" })
if ($StageOnly) {
  Write-Host "staged $stage"
  return
}
} else {
  $stage = $ArchiveOnly
  New-Item -ItemType Directory -Force $Out | Out-Null
  $app = Join-Path $stage 'OpenCode Browser Engine'
  $order = switch ($Component) {
    'Combined' { @('libcef.dll', 'dxcompiler.dll', 'resources.pak', 'icudtl.dat', 'chrome_elf.dll', 'chrome_200_percent.pak', 'v8_context_snapshot.bin', 'chrome_100_percent.pak', 'CREDITS.html', 'LICENSE.txt', 'opencode-browser-engine.exe', 'opencode-browser-engine.dll') }
    'Cef'      { @('libcef.dll', 'dxcompiler.dll', 'resources.pak', 'icudtl.dat', 'chrome_200_percent.pak', 'v8_context_snapshot.bin', 'chrome_100_percent.pak', 'CREDITS.html', 'LICENSE.txt') }
    'Wrapper'  { @('opencode-browser-engine.exe', 'chrome_elf.dll', 'opencode-browser-engine.dll') }
  }
  $locales = if ($Component -ne 'Wrapper' -and (Test-Path (Join-Path $app 'locales'))) {
    @(Get-ChildItem (Join-Path $app 'locales') -Filter *.pak | Sort-Object Name)
  } else { @() }
  $entries = @($order | Where-Object { Test-Path (Join-Path $app $_) }) + @($locales | ForEach-Object { "locales/$($_.Name)" })
  $entries = @($entries | ForEach-Object { "OpenCode Browser Engine/$_" })
}

# 4. The archive: ustar, zstd level 19 (an 8 MB window, so unpacking needs little memory).
$name = switch ($Component) {
  'Combined' { "OpenCode-Browser-Engine-$Version-windows-$Arch.tar.zst" }
  'Cef'      { "OpenCode-Browser-CEF-$CefBuild-windows-$Arch.tar.zst" }
  'Wrapper'  { "OpenCode-Browser-Engine-Wrapper-$Version-windows-$Arch.tar.zst" }
}
$zst = Join-Path $Out $name
Remove-Item $zst -ErrorAction SilentlyContinue
& "$env:SystemRoot\System32\tar.exe" --format ustar --zstd --options 'zstd:compression-level=19' -cf $zst -C $stage @entries
if ($LASTEXITCODE -ne 0) { throw 'tar failed' }
$size = (Get-Item $zst).Length
$sha256 = (Get-FileHash -Algorithm SHA256 $zst).Hash.ToLower()

# 5. The single index (`index.json`) in the release service's manifest shape: holds
#    `windows-<arch>-cef`, `windows-<arch>-wrapper`, and/or `windows-<arch>` under one release.
$indexPath = Join-Path $Out 'index.json'
$targetKey = switch ($Component) {
  'Combined' { "windows-$Arch" }
  'Cef'      { "windows-$Arch-cef" }
  'Wrapper'  { "windows-$Arch-wrapper" }
}
$index = if (Test-Path $indexPath) { Get-Content -Raw $indexPath | ConvertFrom-Json -AsHashtable } else { $null }
if (-not $index -or $index.release.version -ne "$CefBuild-$Revision") {
  $index = @{ schema = 1; artifact = 'browser-engine'; release = @{ version = "$CefBuild-$Revision"; targets = @{} } }
}
$index.release.targets[$targetKey] = @{ url = $name; size = $size; sha256 = $sha256 }
$index | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8NoBOM $indexPath

$raw = (Get-ChildItem $app -Recurse -File | Measure-Object Length -Sum).Sum
Write-Host ("{0}: {1:N0} bytes ({2:N0} unpacked, {3} files, {4} locales)" -f $name, $size, $raw, $entries.Count, $locales.Count)
Write-Host "sha256 $sha256"
