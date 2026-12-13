# opencode-rune-package-office-windows.ps1: release-boundary unpack and deterministic archive
# helper for the Windows office engine (runs inside sign-office-windows in the release
# environment, where only /.github/release/ is checked out).
[CmdletBinding()]
param(
  [Parameter(Mandatory)][ValidateSet('Unpack', 'Archive')][string]$Mode,
  [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Arch,
  [Parameter(Mandatory)][string]$WorkDir,
  [string]$InputTar = '',
  [string]$OutDir = '',
  [string]$Version = ''
)
$ErrorActionPreference = 'Stop'

$Bundle = 'OpenCode Office Engine'
$ExpectedPE = @('opencode-office-engine.exe')

function Assert-CleanBundle([string]$StageRoot) {
  $top = @(Get-ChildItem -LiteralPath $StageRoot -Force)
  if ($top.Count -ne 1 -or $top[0].Name -ne $Bundle -or -not $top[0].PSIsContainer) {
    throw "Expected a single top-level directory '$Bundle' in $StageRoot."
  }
  if (($top[0].Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw "Bundle root '$($top[0].FullName)' is a reparse point."
  }
  $app = $top[0].FullName
  $all = @(Get-ChildItem -LiteralPath $app -Recurse -Force)
  foreach ($item in $all) {
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
      throw "Unexpected reparse point in bundle: $($item.FullName)"
    }
  }
  $files = @($all | Where-Object { -not $_.PSIsContainer })
  $rels = @($files | ForEach-Object { $_.FullName.Substring($app.Length + 1).Replace('\', '/') } | Sort-Object)
  if (($rels -join "`n") -ne ($ExpectedPE -join "`n")) {
    throw "Office engine file allowlist mismatch in ${app}. Expected: [$($ExpectedPE -join ', ')]. Found: [$($rels -join ', ')]."
  }
  $exePath = Join-Path $app 'opencode-office-engine.exe'
  $peBytes = [IO.File]::ReadAllBytes($exePath)
  if ($peBytes.Length -lt 0x100) { throw "$exePath is too small to be a valid PE image." }
  $peOff = [BitConverter]::ToInt32($peBytes, 0x3C)
  $machine = [BitConverter]::ToUInt16($peBytes, $peOff + 4)
  $expectedMachine = if ($Arch -eq 'arm64') { [uint16]0xAA64 } else { [uint16]0x8664 }
  if ($machine -ne $expectedMachine) {
    throw "$exePath has PE Machine 0x$($machine.ToString('x4')), expected 0x$($expectedMachine.ToString('x4')) for windows-$Arch."
  }
  $optMagic = [BitConverter]::ToUInt16($peBytes, $peOff + 24)
  if ($optMagic -ne 0x20B) {
    throw "Unexpected PE optional header magic 0x$($optMagic.ToString('x')) in $exePath."
  }
  return $app
}

$tarExe = Join-Path $env:SystemRoot 'System32\tar.exe'
if (-not (Test-Path -LiteralPath $tarExe)) { throw "Missing Windows tar.exe at $tarExe." }
$stage = Join-Path $WorkDir "windows-$Arch"

if ($Mode -eq 'Unpack') {
  if (-not $InputTar -or -not (Test-Path -LiteralPath $InputTar)) { throw "Missing -InputTar '$InputTar'." }
  $entries = @(& $tarExe -tf $InputTar)
  if ($LASTEXITCODE -ne 0 -or $entries.Count -eq 0) { throw "Could not list tar entries in $InputTar." }
  $verbose = @(& $tarExe -tvf $InputTar)
  if ($LASTEXITCODE -ne 0 -or $verbose.Count -ne $entries.Count) { throw "Could not inspect tar metadata in $InputTar." }
  for ($i = 0; $i -lt $entries.Count; $i++) {
    $raw = $entries[$i]
    $modeChar = if ($verbose[$i].Length -gt 0) { $verbose[$i].Substring(0, 1) } else { '' }
    if ($modeChar -ne '-' -and $modeChar -ne 'd') { throw "Refusing non-regular tar entry ($modeChar): $raw" }
    $norm = $raw.TrimEnd('/')
    if ($norm -match '^[\\/]' -or $norm -match ':' -or $norm.Contains('\') -or ($norm.Split('/') -contains '..') -or ($norm.Split('/') -contains '.')) {
      throw "Refusing unsafe tar path: $raw"
    }
    if ($norm -ne $Bundle -and -not $norm.StartsWith("$Bundle/")) {
      throw "Refusing tar path outside '$Bundle': $raw"
    }
  }
  if (Test-Path -LiteralPath $stage) { Remove-Item -Recurse -Force -LiteralPath $stage }
  New-Item -ItemType Directory -Force -Path $stage | Out-Null
  & $tarExe -xf $InputTar -C $stage
  if ($LASTEXITCODE -ne 0) { throw "Failed to unpack $InputTar." }
  $null = Assert-CleanBundle $stage
  Write-Output "ok - unpacked office windows-$Arch (opencode-office-engine.exe verified)"
  return
}

if ($Version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$') { throw "Invalid -Version '$Version' (expected X.Y.Z.R)." }
if (-not $OutDir) { throw 'Missing -OutDir.' }
$null = Assert-CleanBundle $stage
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$name = "OpenCode-Office-Engine-$Version-windows-$Arch.tar.zst"
$zst = Join-Path $OutDir $name
if (Test-Path -LiteralPath $zst) { Remove-Item -Force -LiteralPath $zst }
& $tarExe --format ustar --zstd --options 'zstd:compression-level=19' -cf $zst -C $stage "$Bundle/opencode-office-engine.exe"
if ($LASTEXITCODE -ne 0) { throw "Failed to archive $name." }
$size = (Get-Item -LiteralPath $zst).Length
$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $zst).Hash.ToLower()
Write-Output "ok - archived $name ($size bytes, sha256 $sha)"
