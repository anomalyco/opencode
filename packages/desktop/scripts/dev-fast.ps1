<#
.SYNOPSIS
  Fast edit-compile-run loop for OpenCode (Rune) on Windows.

.DESCRIPTION
  Runs `opencode-desktop` with the `dev-fast` profile (`debug = 0` on workspace crates, 64 codegen
  units, `rune` at `-O2`; note Windows MSVC still writes a PDB for std/CRT), skips optional stories
  and the office feature crate via `--no-default-features --features knobs`, externalizes
  non-English locales via `OPENCODE_RUNE_BUNDLE_I18N=1` (~8 MiB less `.rdata` per relink while
  keeping all 63 locales available at runtime), and enables plugin hot reload (`--plugin-hot`).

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
$hadBasedirs = Test-Path Env:SCCACHE_BASEDIRS
$prevBasedirs = if ($hadBasedirs) { $env:SCCACHE_BASEDIRS } else { $null }
$hadVerbatim = Test-Path Env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS
$prevVerbatim = if ($hadVerbatim) { $env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS } else { $null }
$touchedEnv = $false

# Inspect the user Cargo config file Cargo selects (`config` takes precedence over `config.toml`)
# using a real TOML 1.0 parser (bun's Bun.TOML.parse or Python 3.11+ tomllib). If a user config
# exists and cannot be parsed, return Unparseable so we skip injection instead of guessing.
function Read-CargoUserConfig {
  $res = @{
    HasBuildRustflags = $false
    HasBasedirs       = $false
    Basedirs          = ''
    HasVerbatim       = $false
    Verbatim          = ''
    Unparseable       = $false
  }
  $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
  $legacyPath = Join-Path $cargoHome 'config'
  $tomlPath = Join-Path $cargoHome 'config.toml'
  $cfgPath = if (Test-Path -LiteralPath $legacyPath) { $legacyPath } elseif (Test-Path -LiteralPath $tomlPath) { $tomlPath } else { $null }
  if (-not $cfgPath) { return $res }

  $jsonOut = $null
  if (Get-Command bun -ErrorAction SilentlyContinue) {
    $js = @'
const fs = require("fs");
const cfg = Bun.TOML.parse(fs.readFileSync(process.argv[1], "utf8"));
const env = (cfg && typeof cfg.env === "object" && cfg.env !== null) ? cfg.env : {};
const readEnv = (k) => {
  if (!Object.prototype.hasOwnProperty.call(env, k)) return { has: false, val: "", ok: true };
  const v = env[k];
  if (typeof v === "string") return { has: true, val: v, ok: true };
  if (v && typeof v === "object" && typeof v.value === "string" && !v.force && !v.relative) return { has: true, val: v.value, ok: true };
  return { has: true, val: "", ok: false };
};
const bd = readEnv("SCCACHE_BASEDIRS");
const vb = readEnv("SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS");
const hasBuildRf = !!(cfg && typeof cfg.build === "object" && cfg.build !== null && Object.prototype.hasOwnProperty.call(cfg.build, "rustflags"));
console.log(JSON.stringify({
  HasBuildRustflags: hasBuildRf,
  HasBasedirs: bd.has,
  Basedirs: bd.val,
  HasVerbatim: vb.has,
  Verbatim: vb.val,
  Unparseable: !(bd.ok && vb.ok),
}));
'@
    $jsonOut = & bun -e $js $cfgPath 2>$null
  } elseif (Get-Command python3 -ErrorAction SilentlyContinue) {
    $py = @'
import json, sys, tomllib
with open(sys.argv[1], "rb") as f:
    cfg = tomllib.load(f)
env = cfg.get("env") if isinstance(cfg.get("env"), dict) else {}
def read_env(k):
    if k not in env:
        return (False, "", True)
    v = env[k]
    if isinstance(v, str):
        return (True, v, True)
    if isinstance(v, dict) and isinstance(v.get("value"), str) and not v.get("force") and not v.get("relative"):
        return (True, v["value"], True)
    return (True, "", False)
bd = read_env("SCCACHE_BASEDIRS")
vb = read_env("SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS")
build = cfg.get("build")
has_brf = isinstance(build, dict) and "rustflags" in build
print(json.dumps({
    "HasBuildRustflags": has_brf,
    "HasBasedirs": bd[0],
    "Basedirs": bd[1],
    "HasVerbatim": vb[0],
    "Verbatim": vb[1],
    "Unparseable": not (bd[2] and vb[2]),
}))
'@
    $jsonOut = & python3 -c $py $cfgPath 2>$null
  }

  if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($jsonOut)) {
    $res.Unparseable = $true
    return $res
  }
  try {
    $obj = $jsonOut | ConvertFrom-Json
    $res.HasBuildRustflags = [bool]$obj.HasBuildRustflags
    $res.HasBasedirs       = [bool]$obj.HasBasedirs
    $res.Basedirs          = [string]$obj.Basedirs
    $res.HasVerbatim       = [bool]$obj.HasVerbatim
    $res.Verbatim          = [string]$obj.Verbatim
    $res.Unparseable       = [bool]$obj.Unparseable
  } catch {
    $res.Unparseable = $true
  }
  return $res
}

Push-Location $root
try {
  if ([string]::IsNullOrEmpty($env:OPENCODE_RUNE_BUNDLE_I18N)) {
    $env:OPENCODE_RUNE_BUNDLE_I18N = '1'
    $setBundleI18n = $true
  }

  if ($useSccache) {
    $cfg = Read-CargoUserConfig
    $explicitEmptyBasedirs = ($hadBasedirs -and $prevBasedirs.Length -eq 0) -or
                             (-not $hadBasedirs -and $cfg.HasBasedirs -and $cfg.Basedirs.Length -eq 0)
    if ($cfg.Unparseable) {
      Write-Warning 'dev-fast: user Cargo config cannot be safely merged (unsupported/forced [env] entry or missing bun/python3 >= 3.11); skipping -Sccache injection to preserve settings.'
    } elseif ($explicitEmptyBasedirs) {
      Write-Warning 'dev-fast: SCCACHE_BASEDIRS is explicitly empty; skipping basedir and --remap-path-prefix injection.'
    } else {
      $touchedEnv = $true
      $basedirsList = [System.Collections.Generic.List[string]]::new()
      $basedirsList.Add($root)
      $sources = @()
      if ($hadBasedirs) { $sources += $prevBasedirs }
      if ($cfg.HasBasedirs -and $cfg.Basedirs.Length -gt 0) { $sources += $cfg.Basedirs }
      foreach ($src in $sources) {
        foreach ($part in ($src -split ';')) {
          $p = $part.Trim()
          if ($p -and ($basedirsList -notcontains $p)) { $basedirsList.Add($p) }
        }
      }
      $env:SCCACHE_BASEDIRS = ($basedirsList -join ';')

      $verbatimList = [System.Collections.Generic.List[string]]::new()
      $vSources = @()
      if ($hadVerbatim) { $vSources += $prevVerbatim }
      if ($cfg.HasVerbatim -and $cfg.Verbatim.Length -gt 0) { $vSources += $cfg.Verbatim }
      foreach ($src in $vSources) {
        foreach ($item in ($src -split ',')) {
          $t = $item.Trim()
          if ($t -and ($verbatimList -notcontains $t)) { $verbatimList.Add($t) }
        }
      }
      foreach ($req in @('CARGO_MANIFEST_DIR', 'CARGO_MANIFEST_PATH')) {
        if ($verbatimList -notcontains $req) { $verbatimList.Add($req) }
      }
      $env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS = ($verbatimList -join ',')

      $hasGlobalFlags = (Test-Path Env:RUSTFLAGS) -or
                        (Test-Path Env:CARGO_ENCODED_RUSTFLAGS) -or
                        (Test-Path Env:CARGO_BUILD_RUSTFLAGS) -or
                        $cfg.HasBuildRustflags
      if ($hasGlobalFlags) {
        Write-Warning 'dev-fast: RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS / build.rustflags is set; skipping --remap-path-prefix injection.'
      } else {
        $hostTriple = ((rustc -vV | Select-String '^host: ').Line -replace '^host: ', '').Trim()
        $rfVar = 'CARGO_TARGET_' + ($hostTriple.ToUpperInvariant() -replace '[-.]', '_') + '_RUSTFLAGS'
        if (Test-Path "Env:$rfVar") {
          Write-Warning "dev-fast: $rfVar is set; skipping --remap-path-prefix injection."
        } else {
          # Serialize as a TOML basic string inside a 1-element array so spaces and backslashes never split.
          $escapedFlag = "--remap-path-prefix=$root=/w" | ConvertTo-Json -Compress
          $cargoArgs += @('--config', "target.$hostTriple.rustflags=[$escapedFlag]")
        }
      }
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
  if ($touchedEnv) {
    if ($hadBasedirs) {
      $env:SCCACHE_BASEDIRS = $prevBasedirs
    } else {
      Remove-Item Env:SCCACHE_BASEDIRS -ErrorAction SilentlyContinue
    }
    if ($hadVerbatim) {
      $env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS = $prevVerbatim
    } else {
      Remove-Item Env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS -ErrorAction SilentlyContinue
    }
  }
}
