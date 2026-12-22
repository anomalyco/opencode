<#
.SYNOPSIS
  Fast edit-compile-run loop for OpenCode (Rune) on Windows.

.DESCRIPTION
  Runs `opencode-desktop` with the `dev-fast` profile (`debug = 0` on workspace crates, 64 codegen
  units, `rune` at `-O2`; note Windows MSVC still writes a PDB for std/CRT), skips optional stories
  and the office feature crate via `--no-default-features --features knobs`, externalizes
  non-English locales via `OPENCODE_RUNE_BUNDLE_I18N=1` (~8 MiB less `.rdata` per relink while
  keeping all locales available at runtime), and enables plugin hot reload (`--plugin-hot`).

  Pass `-Sccache` (or `OPENCODE_DEV_SCCACHE=1`) when using `sccache >= 0.21` across multiple
  git worktrees: remaps the worktree root to `/w` via a Cargo `--config` TOML array (preserving
  hybrid static-CRT flags and paths containing spaces) and sets `SCCACHE_BASEDIRS` while keeping
  `CARGO_MANIFEST_DIR` / `CARGO_MANIFEST_PATH` verbatim so live plugin loading stays worktree-local.

.EXAMPLE
  pwsh scripts/dev-fast.ps1
  pwsh scripts/dev-fast.ps1 -Sccache
  pwsh scripts/dev-fast.ps1 --server http://127.0.0.1:4096
  pwsh scripts/dev-fast.ps1 -Office
#>
param(
  [switch]$Office,
  [switch]$Sccache
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Split-Path $PSScriptRoot -Parent)).Path.TrimEnd('\', '/')
$features = if ($Office -or $env:OPENCODE_DEV_OFFICE -eq '1') { 'knobs,office' } else { 'knobs' }
# Keep build-time plugin embedding available when an env override requires it (matches dev.sh).
$buildChannel = $env:OPENCODE_RUNE_BUILD_CHANNEL
if ($env:OPENCODE_RUNE_EMBED_PLUGINS -eq '1' -or $env:OPENCODE_RUNE_PACKAGED -eq '1' -or (-not [string]::IsNullOrEmpty($buildChannel) -and $buildChannel -cne 'local')) {
  $features = "$features,embed-plugins"
}
$useSccache = $Sccache -or $env:OPENCODE_DEV_SCCACHE -eq '1'

$cargoArgs = @('run', '--profile', 'dev-fast', '-p', 'opencode-desktop', '--no-default-features', '--features', $features)

$hadBundleI18n = Test-Path Env:OPENCODE_RUNE_BUNDLE_I18N
$prevBundleI18n = if ($hadBundleI18n) { $env:OPENCODE_RUNE_BUNDLE_I18N } else { $null }
$setBundleI18n = $false
$sccacheState = $null

Push-Location $root
try {
  if ([string]::IsNullOrEmpty($env:OPENCODE_RUNE_BUNDLE_I18N)) {
    $env:OPENCODE_RUNE_BUNDLE_I18N = '1'
    $setBundleI18n = $true
  }

  if ($useSccache) {
    . (Join-Path $PSScriptRoot 'cargo-sccache.ps1')
    $sc = Resolve-CargoSccache -Caller 'dev-fast' -Remaps @(@{ From = $root; To = '/w' })
    $sccacheState = Enter-CargoSccacheEnv -Config $sc
    if ($sc.Rustflags.Count -gt 0) {
      # Serialize as a TOML basic string inside an array so spaces and backslashes never split.
      $escaped = ($sc.Rustflags | ForEach-Object { Format-TomlString $_ }) -join ','
      $tripleKey = Format-TomlKey $sc.HostTriple
      $cargoArgs += @('--config', "target.$tripleKey.rustflags=[$escaped]")
    }
  }

  $cargoArgs += @('--', '--live', '--plugin-hot') + $Args
  & cargo @cargoArgs
  exit $LASTEXITCODE
} finally {
  Pop-Location
  if ($setBundleI18n) {
    if ($hadBundleI18n) {
      $env:OPENCODE_RUNE_BUNDLE_I18N = $prevBundleI18n
    } else {
      Remove-Item Env:OPENCODE_RUNE_BUNDLE_I18N -ErrorAction SilentlyContinue
    }
  }
  if ($null -ne $sccacheState) {
    Exit-CargoSccacheEnv -State $sccacheState
  }
}
