<#
.SYNOPSIS
  Shared safe `sccache` cross-worktree path-remapping helpers for desktop Cargo scripts.

.DESCRIPTION
  Dot-sourced by `dev-fast.ps1` and `patch-local-rune.ps1`. Reads the active user Cargo config
  file (`$CARGO_HOME/config` before `config.toml`) via `bun` (`Bun.TOML.parse`) or `python3`
  (`tomllib`), merges `SCCACHE_BASEDIRS` and `SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS`, and builds
  `--remap-path-prefix` flags only when they cannot clobber caller or user-config rustflags.
#>

function Read-CargoUserConfig {
  $res = @{
    HasBuildRustflags = $false
    HasBasedirs       = $false
    Basedirs          = ''
    HasVerbatim         = $false
    Verbatim            = ''
    HasAllowIncremental = $false
    Unparseable         = $false
  }
  $homeDir = if ($env:USERPROFILE) { $env:USERPROFILE } else { $env:HOME }
  $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } elseif ($homeDir) { Join-Path $homeDir '.cargo' } else { $null }
  if (-not $cargoHome) { return $res }

  $legacyPath = Join-Path $cargoHome 'config'
  $tomlPath = Join-Path $cargoHome 'config.toml'
  $cfgPath = if (Test-Path -LiteralPath $legacyPath) { $legacyPath } elseif (Test-Path -LiteralPath $tomlPath) { $tomlPath } else { $null }
  if (-not $cfgPath) { return $res }

  $jsonOut = $null
  $exitCode = 1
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
const aiRaw = env["SCCACHE_ALLOW_INCREMENTAL"];
const hasAi = (typeof aiRaw === "string" && aiRaw.trim().length > 0) ||
  !!(aiRaw && typeof aiRaw === "object" && typeof aiRaw.value === "string" && aiRaw.value.trim().length > 0);
const hasBuildRf = !!(cfg && typeof cfg.build === "object" && cfg.build !== null && Object.prototype.hasOwnProperty.call(cfg.build, "rustflags"));
console.log(JSON.stringify({
  HasBuildRustflags: hasBuildRf,
  HasBasedirs: bd.has,
  Basedirs: bd.val,
  HasVerbatim: vb.has,
  Verbatim: vb.val,
  HasAllowIncremental: hasAi,
  Unparseable: !(bd.ok && vb.ok),
}));
'@
    $jsonOut = (& bun -e $js $cfgPath 2>$null) -join "`n"
    $exitCode = $LASTEXITCODE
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
ai_raw = env.get("SCCACHE_ALLOW_INCREMENTAL")
has_ai = (isinstance(ai_raw, str) and bool(ai_raw.strip())) or (
    isinstance(ai_raw, dict) and isinstance(ai_raw.get("value"), str) and bool(ai_raw["value"].strip())
)
build = cfg.get("build")
has_brf = isinstance(build, dict) and "rustflags" in build
print(json.dumps({
    "HasBuildRustflags": has_brf,
    "HasBasedirs": bd[0],
    "Basedirs": bd[1],
    "HasVerbatim": vb[0],
    "Verbatim": vb[1],
    "HasAllowIncremental": has_ai,
    "Unparseable": not (bd[2] and vb[2]),
}))
'@
    $jsonOut = (& python3 -c $py $cfgPath 2>$null) -join "`n"
    $exitCode = $LASTEXITCODE
  }

  if ($exitCode -ne 0 -or [string]::IsNullOrWhiteSpace($jsonOut)) {
    $res.Unparseable = $true
    return $res
  }
  try {
    $obj = $jsonOut | ConvertFrom-Json
    $res.HasBuildRustflags = [bool]$obj.HasBuildRustflags
    $res.HasBasedirs       = [bool]$obj.HasBasedirs
    $res.Basedirs          = [string]$obj.Basedirs
    $res.HasVerbatim         = [bool]$obj.HasVerbatim
    $res.Verbatim            = [string]$obj.Verbatim
    $res.HasAllowIncremental = [bool]$obj.HasAllowIncremental
    $res.Unparseable         = [bool]$obj.Unparseable
  } catch {
    $res.Unparseable = $true
  }
  return $res
}

function Resolve-CargoSccache {
  param(
    [Parameter(Mandatory)][string]$Caller,
    [Parameter(Mandatory)][hashtable[]]$Remaps
  )
  $res = @{
    Applied             = $false
    Basedirs            = ''
    Verbatim            = ''
    HasAllowIncremental = $false
    HostTriple          = ''
    Rustflags           = [string[]]@()
  }

  $hadBasedirs = Test-Path Env:SCCACHE_BASEDIRS
  $prevBasedirs = if ($hadBasedirs) { [string]$env:SCCACHE_BASEDIRS } else { '' }
  $hadVerbatim = Test-Path Env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS
  $prevVerbatim = if ($hadVerbatim) { [string]$env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS } else { '' }

  $cfg = Read-CargoUserConfig
  $explicitEmptyBasedirs = ($hadBasedirs -and $prevBasedirs.Length -eq 0) -or
                           (-not $hadBasedirs -and $cfg.HasBasedirs -and $cfg.Basedirs.Length -eq 0)
  if ($cfg.Unparseable) {
    Write-Warning "${Caller}: user Cargo config cannot be safely merged (unsupported/forced [env] entry or missing bun/python3 >= 3.11); skipping -Sccache injection to preserve settings."
    return $res
  }
  if ($explicitEmptyBasedirs) {
    Write-Warning "${Caller}: SCCACHE_BASEDIRS is explicitly empty; skipping basedir and --remap-path-prefix injection."
    return $res
  }

  $sep = [string][System.IO.Path]::PathSeparator
  $pathCmp = if ($env:OS -eq 'Windows_NT') { [System.StringComparer]::OrdinalIgnoreCase } else { [System.StringComparer]::Ordinal }
  $seenBasedirs = [System.Collections.Generic.HashSet[string]]::new($pathCmp)
  $basedirsList = [System.Collections.Generic.List[string]]::new()
  foreach ($r in $Remaps) {
    $from = [string]$r.From
    if ($from -and $seenBasedirs.Add($from)) { $basedirsList.Add($from) }
  }
  $sources = @()
  if ($hadBasedirs) { $sources += $prevBasedirs }
  if ($cfg.HasBasedirs -and $cfg.Basedirs.Length -gt 0) { $sources += $cfg.Basedirs }
  foreach ($src in $sources) {
    foreach ($part in ($src -split [regex]::Escape($sep))) {
      $p = $part.Trim()
      if ($p -and $seenBasedirs.Add($p)) { $basedirsList.Add($p) }
    }
  }

  $seenVerbatim = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
  $verbatimList = [System.Collections.Generic.List[string]]::new()
  $vSources = @()
  if ($hadVerbatim) { $vSources += $prevVerbatim }
  if ($cfg.HasVerbatim -and $cfg.Verbatim.Length -gt 0) { $vSources += $cfg.Verbatim }
  foreach ($src in $vSources) {
    foreach ($item in ($src -split ',')) {
      $t = $item.Trim()
      if ($t -and $seenVerbatim.Add($t)) { $verbatimList.Add($t) }
    }
  }
  foreach ($req in @('CARGO_MANIFEST_DIR', 'CARGO_MANIFEST_PATH')) {
    if ($seenVerbatim.Add($req)) { $verbatimList.Add($req) }
  }

  $res.Applied = $true
  $res.Basedirs = $basedirsList -join $sep
  $res.Verbatim = $verbatimList -join ','
  $res.HasAllowIncremental = ((Test-Path Env:SCCACHE_ALLOW_INCREMENTAL) -and (-not [string]::IsNullOrWhiteSpace([string]$env:SCCACHE_ALLOW_INCREMENTAL))) -or $cfg.HasAllowIncremental

  $hasGlobalFlags = (Test-Path Env:RUSTFLAGS) -or
                    (Test-Path Env:CARGO_ENCODED_RUSTFLAGS) -or
                    (Test-Path Env:CARGO_BUILD_RUSTFLAGS) -or
                    $cfg.HasBuildRustflags
  if ($hasGlobalFlags) {
    Write-Warning "${Caller}: RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS / build.rustflags is set; skipping --remap-path-prefix injection."
    return $res
  }

  if (-not (Get-Command rustc -ErrorAction SilentlyContinue)) {
    Write-Warning "${Caller}: rustc not found on PATH; skipping --remap-path-prefix injection."
    return $res
  }
  $hostMatches = @(& rustc -vV 2>$null | Select-String '^host: ')
  $hostLine = if ($hostMatches.Count -gt 0) { $hostMatches[0] } else { $null }
  $hostTriple = if ($LASTEXITCODE -eq 0 -and $hostLine) { ($hostLine.Line -replace '^host: ', '').Trim() } else { '' }
  if ([string]::IsNullOrWhiteSpace($hostTriple)) {
    Write-Warning "${Caller}: unable to determine rustc host triple; skipping --remap-path-prefix injection."
    return $res
  }

  $rfVar = 'CARGO_TARGET_' + ($hostTriple.ToUpperInvariant() -replace '[-.]', '_') + '_RUSTFLAGS'
  if (Test-Path "Env:$rfVar") {
    Write-Warning "${Caller}: $rfVar is set; skipping --remap-path-prefix injection."
    return $res
  }

  $flags = [System.Collections.Generic.List[string]]::new()
  foreach ($r in $Remaps) {
    $flags.Add("--remap-path-prefix=$($r.From)=$($r.To)")
  }
  $res.HostTriple = $hostTriple
  $res.Rustflags = $flags.ToArray()
  return $res
}

function Enter-CargoSccacheEnv {
  param(
    [Parameter(Mandatory)][hashtable]$Config
  )
  if (-not $Config.Applied) { return $null }
  $hadBasedirs = Test-Path Env:SCCACHE_BASEDIRS
  $hadVerbatim = Test-Path Env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS
  $state = @{
    HadBasedirs  = $hadBasedirs
    PrevBasedirs = if ($hadBasedirs) { $env:SCCACHE_BASEDIRS } else { $null }
    HadVerbatim  = $hadVerbatim
    PrevVerbatim = if ($hadVerbatim) { $env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS } else { $null }
  }
  $env:SCCACHE_BASEDIRS = $Config.Basedirs
  $env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS = $Config.Verbatim
  return $state
}

function Exit-CargoSccacheEnv {
  param(
    [hashtable]$State
  )
  if ($null -eq $State) { return }
  if ($State.HadBasedirs) {
    $env:SCCACHE_BASEDIRS = $State.PrevBasedirs
  } else {
    Remove-Item Env:SCCACHE_BASEDIRS -ErrorAction SilentlyContinue
  }
  if ($State.HadVerbatim) {
    $env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS = $State.PrevVerbatim
  } else {
    Remove-Item Env:SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS -ErrorAction SilentlyContinue
  }
}

function Format-TomlKey {
  param(
    [Parameter(Mandatory)][string]$Key
  )
  if ($Key -cmatch '^[A-Za-z0-9_-]+$') { return $Key }
  return ($Key | ConvertTo-Json -Compress)
}

function Format-TomlString {
  param(
    [Parameter(Mandatory)][string]$Value
  )
  return ($Value | ConvertTo-Json -Compress)
}
