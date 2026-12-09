# Builds OpenCode (Rune) as it ships: `cargo build --release` (fat LTO and one codegen unit, from
# Cargo.toml's release profile) with the profile-guided optimisation profile of the target,
# `apps/desktop/pgo/<target>.profdata`, when there is one. package.ps1 builds the app through this,
# and so should any release build that times the app: without the profile it's 14-22 % slower per
# frame (notes in apps/desktop/pgo/README.md).
#
#   pwsh apps/desktop/scripts/release.ps1 [-Target <triple>] [-Cargo <command>] [-Package <name>]
#        [-Features <list>] [-StaleProfileOk] [-NoPgo] [-Instrument]
#        [-PgoProfile <path>] [-PgoStamp <path>] [-PgoRawDir <dir>]
#
# PGO resolves to one explicit mode: `instrument`, `use`, or `off`.
#   - `off`: `-NoPgo`, `OPENCODE_NO_PGO=1`, `OPENCODE_RUNE_PGO_USE=0`, a pull request branch
#     matching `no-profile`, or a target with no `.profdata`. Skips both the stale check and
#     `-Cprofile-use` while keeping every other build flag identical for clean A/B comparisons.
#   - `instrument`: `-Instrument`, `OPENCODE_RUNE_PGO_GENERATE=1`, or a pull request branch
#     matching `^pgo-train/` (for targets that carry a profile). Builds with `-Cprofile-generate`
#     for a training run; never distribute or install it.
#   - `use`: default when a `.profdata` exists for the target, or when `-PgoProfile` /
#     `OPENCODE_RUNE_PGO_PROFILE` points at a local candidate `.profdata` (paired with `-PgoStamp`
#     / `OPENCODE_RUNE_PGO_STAMP`, or `<profile>.txt` beside it) so old/new/off compare on one
#     unchanged source tree.
#
# A profile 20 or more app commits older than the code (or one whose training commit isn't in this
# clone's history) is stale: it keeps a quarter of its gain (a day of commits gave 4-8 % per frame
# instead of 23-30 %). Outside the release workflow this refuses to build with one: retrain it first
# (apps/desktop/scripts/pgo.ps1), or pass
# -StaleProfileOk (or set OPENCODE_RUNE_STALE_PROFILE_OK=1, which reaches it through package.ps1) for a
# build whose speed doesn't matter. The release workflow (OPENCODE_RUNE_BUILD_CHANNEL set) only warns.
#
# -Cargo runs cargo another way, such as a build throttle ("pwsh tools/cargo.ps1"). The profile
# rides on CARGO_TARGET_<TRIPLE>_RUSTFLAGS, which cargo joins with .cargo/config.toml's flags for
# that target. The target is always named (`--target`), as pgo.ps1 names it for the training
# build: cargo gives a crate built for a named target other symbol hashes than one built for the
# host, and a profile only applies to the functions it names. So the artifact lands in
# target/<triple>/release/.
#
# Extra flags never change a cargo profile setting: cargo hashes the profile (lto, codegen units,
# debug info) into every symbol's name, and RUSTFLAGS are not in that hash.
#   - `symbols` branch (or OPENCODE_RUNE_SYMBOLS=1): line tables and a PDB beside the binary, with
#     the resolved PGO mode unchanged.
param(
    [string] $Target = '',
    [string] $Cargo = 'cargo',
    [string] $Package = 'opencode-desktop',
    [string] $Features = '',
    [switch] $StaleProfileOk,
    [switch] $NoPgo,
    [switch] $Instrument,
    [string] $PgoProfile = '',
    [string] $PgoStamp = '',
    [string] $PgoRawDir = ''
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
$hostTriple = ((rustc -vV | Select-String '^host: ').Line -replace '^host: ', '').Trim()
$triple = if ($Target) { $Target } else { $hostTriple }

$profileOverride = if ($PgoProfile) { $PgoProfile } elseif ($env:OPENCODE_RUNE_PGO_PROFILE) { $env:OPENCODE_RUNE_PGO_PROFILE } else { '' }
$stampOverride = if ($PgoStamp) { $PgoStamp } elseif ($env:OPENCODE_RUNE_PGO_STAMP) { $env:OPENCODE_RUNE_PGO_STAMP } else { '' }
$rawDir = if ($PgoRawDir) { $PgoRawDir } elseif ($env:OPENCODE_RUNE_PGO_RAW_DIR) { $env:OPENCODE_RUNE_PGO_RAW_DIR } else { 'target/pgo-raw' }

$wantOff = $NoPgo -or $env:OPENCODE_NO_PGO -eq '1' -or $env:OPENCODE_RUNE_PGO_USE -eq '0' -or $env:GITHUB_HEAD_REF -match 'no-profile'
$explicitInstrument = $Instrument -or $env:OPENCODE_RUNE_PGO_GENERATE -eq '1'
$branchInstrument = $env:GITHUB_HEAD_REF -match '^pgo-train/'

if ($explicitInstrument -and $wantOff) {
    throw 'Cannot combine PGO instrumentation (-Instrument / OPENCODE_RUNE_PGO_GENERATE=1) with PGO-off (-NoPgo / OPENCODE_NO_PGO=1 / OPENCODE_RUNE_PGO_USE=0).'
}
if ($profileOverride -and $wantOff) {
    throw 'Cannot combine a candidate profile override (-PgoProfile / OPENCODE_RUNE_PGO_PROFILE) with PGO-off (-NoPgo / OPENCODE_NO_PGO=1 / OPENCODE_RUNE_PGO_USE=0).'
}
if ($profileOverride -and ($explicitInstrument -or $branchInstrument)) {
    throw 'Cannot combine a candidate profile override (-PgoProfile / OPENCODE_RUNE_PGO_PROFILE) with PGO instrumentation (-Instrument / OPENCODE_RUNE_PGO_GENERATE=1 / pgo-train/ branch).'
}

if ($profileOverride) {
    if (-not (Test-Path -LiteralPath $profileOverride -PathType Leaf)) {
        throw "Candidate PGO profile not found: $profileOverride"
    }
    $profdata = (Resolve-Path -LiteralPath $profileOverride).Path
    if ((Get-Item -LiteralPath $profdata).Length -eq 0) {
        throw "Candidate PGO profile is empty: $profdata"
    }
    if ($stampOverride) {
        if (-not (Test-Path -LiteralPath $stampOverride -PathType Leaf)) {
            throw "Candidate PGO stamp not found: $stampOverride"
        }
        $stamp = (Resolve-Path -LiteralPath $stampOverride).Path
    } else {
        $stamp = [IO.Path]::ChangeExtension($profdata, '.txt')
    }
} else {
    $profdata = Join-Path $root "apps/desktop/pgo/$triple.profdata"
    $stamp = if ($stampOverride) {
        if (-not (Test-Path -LiteralPath $stampOverride -PathType Leaf)) {
            throw "PGO stamp not found: $stampOverride"
        }
        (Resolve-Path -LiteralPath $stampOverride).Path
    } else {
        Join-Path $root "apps/desktop/pgo/$triple.txt"
    }
}

$hasProfile = Test-Path -LiteralPath $profdata -PathType Leaf
$offReason = ''
if ($wantOff) {
    $pgoMode = 'off'
    $offReason = if ($NoPgo) { '-NoPgo' } elseif ($env:OPENCODE_NO_PGO -eq '1') { 'OPENCODE_NO_PGO=1' } elseif ($env:OPENCODE_RUNE_PGO_USE -eq '0') { 'OPENCODE_RUNE_PGO_USE=0' } else { 'GITHUB_HEAD_REF matches no-profile' }
} elseif ($explicitInstrument) {
    $pgoMode = 'instrument'
} elseif ($branchInstrument -and $hasProfile) {
    # On `pgo-train/` PR branches, only targets that carry a profile are instrumented (Windows ARM64 stays as it is).
    $pgoMode = 'instrument'
} elseif ($hasProfile) {
    $pgoMode = 'use'
} else {
    $pgoMode = 'off'
    $offReason = "no profile at $profdata"
}

$name = 'CARGO_TARGET_' + ($triple.ToUpperInvariant() -replace '[-.]', '_') + '_RUSTFLAGS'
$before = [Environment]::GetEnvironmentVariable($name)
$symbols = $env:OPENCODE_RUNE_SYMBOLS -eq '1' -or $env:GITHUB_HEAD_REF -match 'symbols'

function Find-LlvmProfdata([string] $HostTriple) {
    if ($env:LLVM_PROFDATA -and (Test-Path -LiteralPath $env:LLVM_PROFDATA -PathType Leaf)) {
        return $env:LLVM_PROFDATA
    }
    $sysroot = (rustc --print sysroot).Trim()
    $candidate = Join-Path $sysroot "lib/rustlib/$HostTriple/bin/llvm-profdata.exe"
    if (Test-Path -LiteralPath $candidate -PathType Leaf) {
        return $candidate
    }
    return $null
}

function Read-StampLine([string[]] $Lines, [string] $Pattern) {
    if (-not $Lines) { return '' }
    $hit = $Lines | Select-String -Pattern $Pattern | Select-Object -First 1
    if ($hit) { return $hit.Line.Trim() }
    return ''
}

switch ($pgoMode) {
    'instrument' {
        if ($rawDir -match '\s') {
            throw "PGO raw profile directory cannot contain whitespace: $rawDir"
        }
        Write-Host "profile-guided: mode=instrument package=$Package target=$triple raw_dir=$rawDir (for training only; not for distribution)"
    }
    'use' {
        if ($profdata -match '\s') {
            throw "PGO profile path cannot contain whitespace: $profdata"
        }
        # Functions changed since the training run keep no counts and build as without a profile; LLVM
        # would warn once per such function.
        $stampLines = if (Test-Path -LiteralPath $stamp -PathType Leaf) { @(Get-Content -LiteralPath $stamp) } else { @() }
        $trained = (Read-StampLine $stampLines '^commit ') -replace '^commit\s+', ''
        # Commits to the app since the training commit; none when the stamp or that commit is missing
        # (a shallow clone, as CI's checkout is, has no history to count).
        $known = $false
        if ($trained) { git -C $root cat-file -e "$trained^{commit}" 2>$null; $known = $LASTEXITCODE -eq 0 }
        $since = if ($known) { [int](git -C $root rev-list --count "$trained..HEAD" -- apps features crates Cargo.toml Cargo.lock ':(exclude)apps/desktop/pgo/**') } else { $null }
        $age = if ($null -ne $since) { "$since commits to the app since" } else { 'its age unknown (the training commit is not in this clone)' }
        # The Rune rev the profile was trained at against the one this build pins. A profile names functions by their mangled
        # symbols, and the symbol hash of every crate from the Rune repo (rune, winit, wgpu, ...) and of every crate depending
        # on it changes with the pinned rev, so a profile trained at another rev names none of them: about 96 % of its counts.
        # Measured on Windows (shipping builds of one commit): such a build is as fast as one without a profile, and a profile
        # trained on the code it ships with is 11-14 % faster per stream commit.
        $runeTrained = (Read-StampLine $stampLines '^rune ') -replace '^rune\s+', ''
        $runeNow = @([regex]::Matches((Get-Content (Join-Path $root 'Cargo.lock') -Raw), 'anomalyco/rune\?rev=([0-9a-f]{40})') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
        $orphaned = $runeTrained -and ($runeNow.Count -ne 1 -or $runeNow[0] -ne $runeTrained)
        $runeTrainedShort = if ($runeTrained.Length -ge 8) { $runeTrained.Substring(0, 8) } elseif ($runeTrained) { $runeTrained } else { '?' }
        $runeNowShort = ($runeNow | ForEach-Object { if ($_.Length -ge 8) { $_.Substring(0, 8) } else { $_ } }) -join ', '
        if ($orphaned) { $age = "trained at Rune $runeTrainedShort, but this build pins Rune $runeNowShort, so it names none of Rune's functions or the app's; $age" }

        $profHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $profdata).Hash.ToLowerInvariant().Substring(0, 12)
        $trainedShort = if ($trained.Length -ge 12) { $trained.Substring(0, 12) } elseif ($trained) { $trained } else { '?' }
        $totalFunctions = (Read-StampLine $stampLines '^Total functions:') -replace '^Total functions:\s*', ''
        $maxFnCount = (Read-StampLine $stampLines '^Maximum function count:') -replace '^Maximum function count:\s*', ''
        $matchedLine = (Read-StampLine $stampLines '^matched_functions\s+') -replace '^matched_functions\s+', ''
        $rekeyLine = (Read-StampLine $stampLines '^re-keyed:\s*') -replace '^re-keyed:\s*', ''
        $profdataTool = Find-LlvmProfdata $hostTriple
        $llvmSource = 'stamp'
        if ($profdataTool) {
            try {
                $showOut = @(& $profdataTool show $profdata 2>$null)
                if ($LASTEXITCODE -eq 0 -and $showOut.Count -gt 0) {
                    $llvmSource = 'llvm-profdata'
                    $tf = $showOut | Select-String '^Total functions:\s*(\d+)' | Select-Object -First 1
                    if ($tf) { $totalFunctions = $tf.Matches[0].Groups[1].Value }
                    $mf = $showOut | Select-String '^Maximum function count:\s*(\d+)' | Select-Object -First 1
                    if ($mf) { $maxFnCount = $mf.Matches[0].Groups[1].Value }
                }
            } catch {
                # Optional metadata probe; never fail the build if llvm-profdata cannot inspect the file.
            }
        }
        $meta = @(
            "mode=use"
            "package=$Package"
            "target=$triple"
            "profile=$profdata"
            "sha256=$profHash"
            "commit=$trainedShort"
            "rune=$runeTrainedShort"
            "rune_now=$runeNowShort"
            "total_functions=$(if ($totalFunctions) { $totalFunctions } else { '?' })($llvmSource)"
            if ($maxFnCount) { "max_fn_count=$maxFnCount" }
            if ($matchedLine) { "matched=$matchedLine" }
            if ($rekeyLine) { "rekey=[$rekeyLine]" }
        ) -join ' '
        Write-Host "profile-guided: $meta ($age)"
        if ($null -eq $since -or $since -ge 20 -or $orphaned) {
            $why = "the profile-guided optimisation profile is stale ($age): it no longer names most of the code, so the build keeps a quarter of its speed-up. Retrain it (apps/desktop/scripts/pgo.ps1, apps/desktop/pgo/README.md)"
            $ok = $StaleProfileOk -or $env:OPENCODE_RUNE_STALE_PROFILE_OK -eq '1'
            if ($env:GITHUB_ACTIONS -eq 'true' -and $env:OPENCODE_RUNE_BUILD_CHANNEL) {
                # The release workflow's call (docs/releasing.md); refusing there is its owner's decision.
                if ($env:GITHUB_ACTIONS) { Write-Host "::warning::$why" } else { Write-Warning $why }
            } elseif ($ok) {
                Write-Warning "$why (building anyway: -StaleProfileOk)"
            } else {
                throw "$why; or pass -StaleProfileOk (OPENCODE_RUNE_STALE_PROFILE_OK=1) for a build whose speed doesn't matter"
            }
        }
    }
    'off' {
        Write-Host "profile-guided: mode=off package=$Package target=$triple reason=$offReason"
    }
}

try {
    $flags = @(
        switch ($pgoMode) {
            'instrument' { "-Cprofile-generate=$rawDir" }
            'use' { "-Cprofile-use=$profdata"; '-Cllvm-args=-no-pgo-warn-mismatch' }
            'off' { }
        }
        # After cargo's own flags, so these win over the release profile's "no debug info".
        if ($symbols) { '-Cdebuginfo=line-tables-only'; '-Cstrip=none' }
    )
    if ($flags) { [Environment]::SetEnvironmentVariable($name, (@($before) + $flags | Where-Object { $_ }) -join ' ') }
    $parts = $Cargo -split ' '
    $targetArgs = @('--target', $triple)
    $featureArgs = if ($Features) { @('--features', $Features) } else { @() }
    & $parts[0] @($parts | Select-Object -Skip 1) build --release -p $Package @targetArgs @featureArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
} finally {
    [Environment]::SetEnvironmentVariable($name, $before)
}
