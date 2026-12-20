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
# Orphan guard (Rune pin identity): before printing the final mode or adding compiler flags, an
# implicit checked-in profile compares the full 40-char `rune` SHA in its stamp against the unique
# `anomalyco/rune` pin in Cargo.lock. On a confirmed mismatch or unverifiable identity (missing or
# malformed stamp/lockfile, or multiple lock pins), this warns with both revisions and automatically
# falls back to `off` (omitting both `-Cprofile-use` and `-Cllvm-args=-no-pgo-warn-mismatch`)
# instead of shipping an orphaned profile. Pass -StaleProfileOk (or OPENCODE_RUNE_STALE_PROFILE_OK=1,
# which reaches it through package.ps1) or an explicit -PgoProfile / OPENCODE_RUNE_PGO_PROFILE
# candidate to force use (for example, the `old` A/B baseline). A stamp-only override (-PgoStamp /
# OPENCODE_RUNE_PGO_STAMP) does not bypass the orphan guard.
#
# Commit age is checked separately when the Rune pin matches: a profile 20 or more app commits older
# than the code (or one whose training commit isn't an ancestor in this clone's history) warns in
# release CI (GITHUB_ACTIONS=true with OPENCODE_RUNE_BUILD_CHANNEL set) while keeping `mode=use`,
# and refuses outside release CI unless -StaleProfileOk (OPENCODE_RUNE_STALE_PROFILE_OK=1) or an
# explicit -PgoProfile is passed.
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
#   - `OPENCODE_RUNE_SHARE_GENERICS=0`: disable `-Zshare-generics=yes` (normally enabled on
#     non-fat-LTO, non-incremental units via `apps/desktop/scripts/rustc-share-generics.rs`
#     when none of `RUSTC_WRAPPER`, `CARGO_BUILD_RUSTC_WRAPPER`, `RUSTC_WORKSPACE_WRAPPER`,
#     or `CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER` is set).
#   - `OPENCODE_RUNE_REMAP_PATHS=0`: disable `--remap-path-prefix` for workspace and Cargo home
#     prefixes (also skipped when `OPENCODE_RUNE_SYMBOLS=1`, a `symbols` branch,
#     `OPENCODE_RUNE_KEEP_SYMBOLS=1`, debuginfo/debug-assertions, or an existing
#     `--remap-path-prefix` is active). Appended to whichever of `CARGO_ENCODED_RUSTFLAGS`,
#     `RUSTFLAGS`, or `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` is active so `.cargo/config.toml`'s
#     `[target.'cfg(...)']` hybrid CRT flags stay intact when neither global var is set.
param(
    [string] $Target = '',
    [string] $Cargo = 'cargo',
    [string] $Package = 'opencode-desktop',
    [string] $Features = '',
    [ValidateSet('release', 'release-thin', 'release-quick')] [string] $Profile = 'release',
    [switch] $StaleProfileOk,
    [switch] $NoPgo,
    [switch] $Instrument,
    [string] $PgoProfile = '',
    [string] $PgoStamp = '',
    [string] $PgoRawDir = ''
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
$rustcVersion = @(rustc -vV)
if ($LASTEXITCODE -ne 0) { throw 'rustc -vV failed' }
$hostTriple = (($rustcVersion | Select-String '^host: ').Line -replace '^host: ', '').Trim()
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
} elseif ($Profile -ne 'release' -and -not $profileOverride) {
    $pgoMode = 'off'
    $offReason = "non-release profile ($Profile)"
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

function Write-PgoWarning([string] $Message) {
    if ($env:GITHUB_ACTIONS -eq 'true') {
        Write-Host "::warning::$Message"
    } else {
        Write-Warning $Message
    }
}

function Get-RustflagsState([string] $Raw, [bool] $Encoded) {
    $Tokens = if ($Encoded) {
        if ([string]::IsNullOrEmpty($Raw)) { @() } else { @($Raw.Split([char]0x1f)) }
    } else {
        if ([string]::IsNullOrWhiteSpace($Raw)) { @() } else { @($Raw.Trim() -split '\s+') }
    }
    $hasRemap = $false
    $hasDebuginfo = $false
    $hasDebugAssertions = $false
    $pending = ''
    foreach ($tok in @($Tokens)) {
        if ([string]::IsNullOrEmpty($tok)) { continue }
        $cgVal = $null
        if ($pending -ne '') {
            if ($pending -ceq '-C' -or $pending -ceq '--codegen') { $cgVal = $tok }
            $pending = ''
        } elseif ($tok -ceq '--') {
            break
        } elseif ($tok -ceq '-C' -or $tok -ceq '--codegen') {
            $pending = $tok
        } elseif ($tok -ceq '--remap-path-prefix') {
            $hasRemap = $true
            $pending = $tok
        } elseif ($tok.StartsWith('--remap-path-prefix=', [System.StringComparison]::Ordinal)) {
            $hasRemap = $true
        } elseif ($tok -ceq '-g') {
            $hasDebuginfo = $true
        } elseif ($tok.StartsWith('-C', [System.StringComparison]::Ordinal)) {
            $cgVal = $tok.Substring(2)
        } elseif ($tok.StartsWith('--codegen=', [System.StringComparison]::Ordinal)) {
            $cgVal = $tok.Substring(10)
        } elseif ($tok -cin @('-Z', '--target', '--crate-type', '--print', '--out-dir', '-o', '-L', '-l', '--extern', '--crate-name', '--cfg', '--check-cfg', '--emit', '--sysroot', '--cap-lints', '--edition', '--error-format', '--json', '--color', '--explain', '--force-warn', '-A', '-W', '-D', '-F', '--allow', '--warn', '--deny', '--forbid')) {
            $pending = $tok
        }
        if ($null -ne $cgVal) {
            if ($cgVal -ceq 'debuginfo=0' -or $cgVal -ceq 'debuginfo=none') {
                $hasDebuginfo = $false
            } elseif ($cgVal.StartsWith('debuginfo=', [System.StringComparison]::Ordinal)) {
                $hasDebuginfo = $true
            } elseif ($cgVal -cin @('debug-assertions=no', 'debug-assertions=n', 'debug-assertions=false', 'debug-assertions=off')) {
                $hasDebugAssertions = $false
            } elseif ($cgVal -ceq 'debug-assertions' -or $cgVal.StartsWith('debug-assertions=', [System.StringComparison]::Ordinal)) {
                $hasDebugAssertions = $true
            }
        }
    }
    return @{ HasRemap = $hasRemap; HasDebug = ($hasDebuginfo -or $hasDebugAssertions) }
}

$isExplicitProfile = [bool]$profileOverride
$staleOk = $StaleProfileOk -or $env:OPENCODE_RUNE_STALE_PROFILE_OK -eq '1'
$isReleaseCi = $env:GITHUB_ACTIONS -eq 'true' -and [bool]$env:OPENCODE_RUNE_BUILD_CHANNEL

switch ($pgoMode) {
    'instrument' {
        if ($rawDir -match '\s') {
            throw "PGO raw profile directory cannot contain whitespace: $rawDir"
        }
        Write-Host "profile-guided: mode=instrument package=$Package target=$triple raw_dir=$rawDir (for training only; not for distribution)"
    }
    'use' {
        # Compare full Rune pin identity BEFORE printing the final mode or adding compiler flags.
        # A profile names functions by their mangled symbols, and every crate from anomalyco/rune
        # (and every crate depending on it) changes its crate disambiguator hash when the Rune pin
        # advances. Applying a mismatched profile orphans ~99% of entries and bloats .text.
        $stampExists = Test-Path -LiteralPath $stamp -PathType Leaf
        $stampLines = if ($stampExists) { @(Get-Content -LiteralPath $stamp) } else { @() }
        $trained = ((Read-StampLine $stampLines '^commit\s+') -replace '^commit\s+', '').Trim()
        $runeTrainedRaw = ((Read-StampLine $stampLines '^rune\s+') -replace '^rune\s+', '').Trim()
        $runeTrained = $runeTrainedRaw.ToLowerInvariant()
        $runeTrainedValid = $runeTrained -match '^[0-9a-f]{40}$'

        $lockPath = Join-Path $root 'Cargo.lock'
        $lockExists = Test-Path -LiteralPath $lockPath -PathType Leaf
        [string[]] $runeNow = @(if ($lockExists) {
            [regex]::Matches((Get-Content -LiteralPath $lockPath -Raw), 'anomalyco/rune\?rev=([0-9a-fA-F]+)') |
                ForEach-Object { $_.Groups[1].Value.ToLowerInvariant() } |
                Sort-Object -Unique
        })
        $runeNowValid = ($runeNow.Count -eq 1) -and ($runeNow[0] -match '^[0-9a-f]{40}$')

        if ($runeTrainedValid -and $runeNowValid) {
            if ($runeTrained -eq $runeNow[0]) {
                $pinStatus = 'match'
                $pinDetail = ''
            } else {
                $pinStatus = 'mismatch'
                $pinDetail = "stamp=$runeTrained != Cargo.lock=$($runeNow[0])"
            }
        } else {
            $pinStatus = 'unverifiable'
            $reasons = @(
                if (-not $stampExists) { "stamp missing at $stamp" }
                elseif (-not $runeTrainedValid) { "stamp rune SHA missing or malformed ('$runeTrainedRaw')" }
                if (-not $lockExists) { "Cargo.lock missing at $lockPath" }
                elseif ($runeNow.Count -eq 0) { 'no anomalyco/rune pin in Cargo.lock' }
                elseif ($runeNow.Count -gt 1) { "multiple anomalyco/rune pins in Cargo.lock ($($runeNow -join ', '))" }
                elseif ($runeNow[0] -notmatch '^[0-9a-f]{40}$') { "malformed anomalyco/rune pin in Cargo.lock ('$($runeNow[0])')" }
            )
            $pinDetail = $reasons -join '; '
        }

        $runeTrainedDisplay = if ($runeTrained) { $runeTrained } else { '?' }
        $runeNowDisplay = if ($runeNow.Count -gt 0) { $runeNow -join ',' } else { '?' }
        $runeTrainedShort = if ($runeTrained.Length -ge 8) { $runeTrained.Substring(0, 8) } elseif ($runeTrained) { $runeTrained } else { '?' }
        $runeNowShort = if ($runeNow.Count -gt 0) { ($runeNow | ForEach-Object { if ($_.Length -ge 8) { $_.Substring(0, 8) } else { $_ } }) -join ', ' } else { '?' }

        if ($pinStatus -ne 'match' -and -not $isExplicitProfile -and -not $staleOk) {
            $pgoMode = 'off'
            if ($pinStatus -eq 'mismatch') {
                $offReason = "rune pin mismatch ($pinDetail)"
                Write-PgoWarning "PGO orphan guard: confirmed Rune pin mismatch for $profdata ($pinDetail). Falling back to mode=off (skipping -Cprofile-use) to avoid shipping an orphaned profile. Refresh or re-key the profile (apps/desktop/pgo/README.md), or pass -StaleProfileOk (OPENCODE_RUNE_STALE_PROFILE_OK=1) to force use."
            } else {
                $offReason = "unverifiable rune pin ($pinDetail)"
                Write-PgoWarning "PGO orphan guard: unverifiable Rune pin identity for $profdata ($pinDetail). Falling back to mode=off (skipping -Cprofile-use). Fix the stamp or Cargo.lock, or pass -StaleProfileOk (OPENCODE_RUNE_STALE_PROFILE_OK=1) to force use."
            }
            Write-Host "profile-guided: mode=off package=$Package target=$triple profile=$profdata stamp_rune=$runeTrainedDisplay lock_rune=$runeNowDisplay reason=$offReason"
        } else {
            if ($profdata -match '\s') {
                throw "PGO profile path cannot contain whitespace: $profdata"
            }
            # Commits to the app since the training commit; unknown when the stamp or commit is
            # missing (shallow clone) or not an ancestor of HEAD. History alone does not prove
            # symbol orphaning when the Rune pin matches.
            $known = $false
            $isAncestor = $false
            if ($trained) {
                git -C $root cat-file -e "$trained^{commit}" 2>$null
                $known = $LASTEXITCODE -eq 0
                if ($known) {
                    git -C $root merge-base --is-ancestor $trained HEAD 2>$null
                    $isAncestor = $LASTEXITCODE -eq 0
                }
            }
            $since = if ($isAncestor) { [int](git -C $root rev-list --count "$trained..HEAD" -- apps features crates Cargo.toml Cargo.lock ':(exclude)apps/desktop/pgo/**') } else { $null }
            $age = if ($null -ne $since) {
                "$since commits to the app since"
            } elseif ($known) {
                'its age unknown (the training commit is not an ancestor of HEAD)'
            } else {
                'its age unknown (the training commit is not in this clone)'
            }
            if ($pinStatus -eq 'mismatch') {
                $age = "trained at Rune $runeTrainedShort, but this build pins Rune $runeNowShort ($pinDetail); $age"
            } elseif ($pinStatus -eq 'unverifiable') {
                $age = "Rune pin unverifiable ($pinDetail); $age"
            }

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

            if ($pinStatus -ne 'match') {
                $overrideBy = if ($isExplicitProfile -and $staleOk) { '-PgoProfile + -StaleProfileOk' } elseif ($isExplicitProfile) { '-PgoProfile' } else { '-StaleProfileOk' }
                if ($pinStatus -eq 'mismatch') {
                    Write-PgoWarning "PGO orphan guard overridden ($overrideBy): applying $profdata despite Rune pin mismatch ($pinDetail)."
                } else {
                    Write-PgoWarning "PGO orphan guard overridden ($overrideBy): applying $profdata despite unverifiable Rune pin ($pinDetail)."
                }
            } elseif ($null -eq $since -or $since -ge 20) {
                $why = "the profile-guided optimisation profile is stale ($age); Rune pin matches ($runeTrainedShort), so symbols may still apply, but retrain it (apps/desktop/scripts/pgo.ps1, apps/desktop/pgo/README.md)"
                if ($isReleaseCi) {
                    Write-PgoWarning $why
                } elseif ($staleOk) {
                    Write-Warning "$why (building anyway: -StaleProfileOk)"
                } elseif ($isExplicitProfile) {
                    Write-Warning "$why (building anyway: -PgoProfile)"
                } else {
                    throw "$why; or pass -StaleProfileOk (OPENCODE_RUNE_STALE_PROFILE_OK=1) for a build whose speed doesn't matter"
                }
            }
        }
    }
    'off' {
        Write-Host "profile-guided: mode=off package=$Package target=$triple reason=$offReason"
    }
}

$hadEncodedRustflags = Test-Path -LiteralPath 'Env:CARGO_ENCODED_RUSTFLAGS'
$hadRustflags = Test-Path -LiteralPath 'Env:RUSTFLAGS'
$prevEncodedRustflags = if ($hadEncodedRustflags) { [Environment]::GetEnvironmentVariable('CARGO_ENCODED_RUSTFLAGS') } else { $null }
$prevRustflags = if ($hadRustflags) { [Environment]::GetEnvironmentVariable('RUSTFLAGS') } else { $null }
$prevBuildRustflags = [Environment]::GetEnvironmentVariable('CARGO_BUILD_RUSTFLAGS')
$hasEncodedRustflags = -not [string]::IsNullOrEmpty($prevEncodedRustflags)
$hasRustflags = -not [string]::IsNullOrEmpty($prevRustflags)
$setEncodedRustflags = $false
$setRustflags = $false
$prevRustcWrapper = [Environment]::GetEnvironmentVariable('RUSTC_WRAPPER')
$setRustcWrapper = $false
try {
    # PowerShell 7.5+ (.NET 9+) can retain explicitly empty (`""`) Windows environment variables
    # (for example after `SetEnvironmentVariable(name, $null)`). Cargo treats an empty global
    # `CARGO_ENCODED_RUSTFLAGS` or `RUSTFLAGS` as an active override that suppresses
    # `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` and `.cargo/config.toml`'s hybrid CRT flags, so remove
    # them for the duration of the build and restore their exact original state in `finally`.
    if ($hadEncodedRustflags -and -not $hasEncodedRustflags) {
        Remove-Item -LiteralPath 'Env:CARGO_ENCODED_RUSTFLAGS' -ErrorAction SilentlyContinue
        $setEncodedRustflags = $true
    }
    if ($hadRustflags -and -not $hasRustflags) {
        Remove-Item -LiteralPath 'Env:RUSTFLAGS' -ErrorAction SilentlyContinue
        $setRustflags = $true
    }
    $flags = @(
        switch ($pgoMode) {
            'instrument' { "-Cprofile-generate=$rawDir" }
            'use' { "-Cprofile-use=$profdata"; '-Cllvm-args=-no-pgo-warn-mismatch' }
            'off' { }
        }
        # Keep dead-COMDAT stripping and identical COMDAT folding enabled on Windows release links
        # (even when -Cdebuginfo turns /DEBUG on, which defaults both off) without slowing down
        # dev/dev-fast links or folding symbols during debugging or PGO instrumentation.
        if ($triple -like '*-windows-msvc' -and $pgoMode -ne 'instrument' -and $env:OPENCODE_RUNE_ICF -ne '0' -and (-not $before -or $before -notmatch '(?i)/OPT:')) {
            '-Clink-arg=/OPT:REF,ICF'
        }
        # After cargo's own flags, so these win over the release profile's "no debug info".
        if ($symbols) { '-Cdebuginfo=line-tables-only'; '-Cstrip=none' }
    )
    $profileEnv = $Profile.ToUpperInvariant() -replace '-', '_'
    $profileDebug = [Environment]::GetEnvironmentVariable("CARGO_PROFILE_${profileEnv}_DEBUG")
    # `release-thin` and `release-quick` inherit from `release` in Cargo.toml; a profile-specific
    # env var still takes precedence over `CARGO_PROFILE_RELEASE_*` when non-empty.
    if ([string]::IsNullOrWhiteSpace($profileDebug) -and $Profile -ne 'release') {
        $profileDebug = [Environment]::GetEnvironmentVariable('CARGO_PROFILE_RELEASE_DEBUG')
    }
    $profileDebugAssert = [Environment]::GetEnvironmentVariable("CARGO_PROFILE_${profileEnv}_DEBUG_ASSERTIONS")
    if ([string]::IsNullOrWhiteSpace($profileDebugAssert) -and $Profile -ne 'release') {
        $profileDebugAssert = [Environment]::GetEnvironmentVariable('CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS')
    }
    $hasProfileDebug = (-not [string]::IsNullOrWhiteSpace($profileDebug) -and $profileDebug.Trim().ToLowerInvariant() -notin @('0', 'false', 'none')) -or
        (-not [string]::IsNullOrWhiteSpace($profileDebugAssert) -and $profileDebugAssert.Trim().ToLowerInvariant() -in @('1', 'true', 'yes', 'on'))
    $encodedState = Get-RustflagsState $prevEncodedRustflags $true
    $rustflagsState = Get-RustflagsState $prevRustflags $false
    $targetState = Get-RustflagsState $before $false
    $buildState = Get-RustflagsState $prevBuildRustflags $false
    $activeState = if ($hasEncodedRustflags) {
        $encodedState
    } elseif ($hasRustflags) {
        $rustflagsState
    } elseif (-not [string]::IsNullOrWhiteSpace($before)) {
        $targetState
    } else {
        $buildState
    }
    $hasCallerRemap = $encodedState.HasRemap -or $rustflagsState.HasRemap -or $targetState.HasRemap -or $buildState.HasRemap
    if ($env:OPENCODE_RUNE_REMAP_PATHS -ne '0' -and
        $env:OPENCODE_RUNE_KEEP_SYMBOLS -ne '1' -and
        -not $symbols -and
        -not $hasProfileDebug -and
        -not $activeState.HasDebug -and
        -not $hasCallerRemap) {
        # Emit general -> specific (rustc applies the last matching --remap-path-prefix).
        # Git checkouts stay mapped at `git/checkouts` (rev-independent) so bumping a pinned git
        # revision does not change global target rustflags and invalidate every crate's fingerprint.
        $remapPairs = [System.Collections.Generic.List[string[]]]::new()
        $rootNorm = $root.TrimEnd('\', '/')
        if ($rootNorm -and $rootNorm -notmatch '^[A-Za-z]:$') {
            $remapPairs.Add([string[]]@($rootNorm, ''))
        }
        if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
            $tdRaw = $env:CARGO_TARGET_DIR.Trim()
            if ($tdRaw -match '^(?:[A-Za-z]:[/\\]|\\\\|/)') {
                $tdNorm = [IO.Path]::GetFullPath($tdRaw).TrimEnd('\', '/')
                if ($tdNorm -and $tdNorm -notmatch '^[A-Za-z]:$' -and $tdNorm -ne $rootNorm) {
                    $remapPairs.Add([string[]]@($tdNorm, 'target'))
                }
            }
        }
        $cargoHomeRaw = if (-not [string]::IsNullOrWhiteSpace($env:CARGO_HOME)) {
            $env:CARGO_HOME.Trim()
        } elseif (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
            Join-Path $env:USERPROFILE '.cargo'
        } elseif (-not [string]::IsNullOrWhiteSpace($HOME)) {
            Join-Path $HOME '.cargo'
        } else {
            $null
        }
        if ($cargoHomeRaw -and $cargoHomeRaw -match '^(?:[A-Za-z]:[/\\]|\\\\|/)') {
            $cargoHome = [IO.Path]::GetFullPath($cargoHomeRaw).TrimEnd('\', '/')
            if ($cargoHome -and $cargoHome -notmatch '^[A-Za-z]:$') {
                $regSrc = Join-Path (Join-Path $cargoHome 'registry') 'src'
                $gitCheckouts = Join-Path (Join-Path $cargoHome 'git') 'checkouts'
                $remapPairs.Add([string[]]@($cargoHome, 'cargo'))
                $remapPairs.Add([string[]]@($regSrc, 'registry'))
                # Include Cargo 1.85+'s deterministic crates.io sparse index dir up front so cold
                # and warm runners emit identical target rustflags even before `cargo build` unpacks.
                $defaultIdxName = 'index.crates.io-1949cf8c6b5b557f'
                $remapPairs.Add([string[]]@((Join-Path $regSrc $defaultIdxName), ''))
                if (Test-Path -LiteralPath $regSrc -PathType Container) {
                    foreach ($idxDir in @(Get-ChildItem -LiteralPath $regSrc -Directory -ErrorAction SilentlyContinue | Sort-Object Name)) {
                        if ($idxDir.Name -ne $defaultIdxName) {
                            $remapPairs.Add([string[]]@((Join-Path $regSrc $idxDir.Name), ''))
                        }
                    }
                }
                $remapPairs.Add([string[]]@($gitCheckouts, 'git'))
            }
        }
        $remapFlags = [System.Collections.Generic.List[string]]::new()
        $skippedWhitespace = 0
        $unitSep = [char]0x1f
        foreach ($pair in $remapPairs) {
            $from = $pair[0]
            $to = $pair[1]
            if ($hasEncodedRustflags) {
                if ($from.IndexOf($unitSep) -ge 0 -or $from.IndexOf([char]0) -ge 0) { continue }
            } elseif ($from -match '\s') {
                $skippedWhitespace++
                continue
            }
            $remapFlags.Add("--remap-path-prefix=$from=$to")
        }
        if ($skippedWhitespace -gt 0) {
            Write-Warning "remap-paths: skipped $skippedWhitespace prefix(es) containing whitespace because whitespace-separated rustflags cannot encode spaces safely."
        }
        if ($remapFlags.Count -gt 0) {
            if ($hasEncodedRustflags) {
                $joined = (@($prevEncodedRustflags) + $remapFlags.ToArray()) -join $unitSep
                [Environment]::SetEnvironmentVariable('CARGO_ENCODED_RUSTFLAGS', $joined)
                $setEncodedRustflags = $true
            } elseif ($hasRustflags) {
                [Environment]::SetEnvironmentVariable('RUSTFLAGS', (@($prevRustflags) + $remapFlags.ToArray() | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }) -join ' ')
                $setRustflags = $true
            } else {
                $flags = @($flags) + $remapFlags.ToArray()
            }
        }
    }
    if ($flags) { [Environment]::SetEnvironmentVariable($name, (@($before) + $flags | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }) -join ' ') }
    if ([string]::IsNullOrEmpty($prevRustcWrapper) -and
        [string]::IsNullOrEmpty($env:CARGO_BUILD_RUSTC_WRAPPER) -and
        [string]::IsNullOrEmpty($env:RUSTC_WORKSPACE_WRAPPER) -and
        [string]::IsNullOrEmpty($env:CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER) -and
        $env:OPENCODE_RUNE_SHARE_GENERICS -ne '0') {
        # Enable `-Zshare-generics=yes` on non-fat-LTO, non-incremental units through a tiny
        # native wrapper (CreateProcessW avoids cmd.exe's 8,191-char limit and keeps
        # RUSTC_BOOTSTRAP=1 scoped strictly to those child rustc invocations, never to
        # build-script probes). Compiled for the build host, not `--target`.
        $wrapperSrc = Join-Path $PSScriptRoot 'rustc-share-generics.rs'
        if (-not (Test-Path -LiteralPath $wrapperSrc -PathType Leaf)) {
            throw "rustc wrapper source not found: $wrapperSrc"
        }
        $targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
        $wrapperDir = Join-Path $targetDir 'rustc-wrapper'
        $wrapperExe = Join-Path $wrapperDir 'rustc-share-generics.exe'
        $wrapperStamp = "$wrapperExe.version"
        $rustcVersionText = ($rustcVersion -join "`n").Trim()
        $needWrapperBuild = -not (Test-Path -LiteralPath $wrapperExe -PathType Leaf) -or
            ((Get-Item -LiteralPath $wrapperSrc).LastWriteTimeUtc -gt (Get-Item -LiteralPath $wrapperExe).LastWriteTimeUtc) -or
            -not (Test-Path -LiteralPath $wrapperStamp -PathType Leaf) -or
            ((Get-Content -LiteralPath $wrapperStamp -Raw) -ne $rustcVersionText)
        if ($needWrapperBuild) {
            New-Item -ItemType Directory -Force -Path $wrapperDir | Out-Null
            $wrapperTmp = Join-Path $wrapperDir "rustc-share-generics-$PID.exe"
            $wrapperTmpPdb = [IO.Path]::ChangeExtension($wrapperTmp, '.pdb')
            try {
                & rustc --edition 2021 -C opt-level=2 -C debuginfo=0 --crate-name rustc_share_generics -o $wrapperTmp $wrapperSrc
                if ($LASTEXITCODE -ne 0) { throw "compiling $wrapperSrc failed" }
                Move-Item -LiteralPath $wrapperTmp -Destination $wrapperExe -Force
                Set-Content -LiteralPath $wrapperStamp -Value $rustcVersionText -NoNewline -Encoding ASCII
            } finally {
                foreach ($tmp in @($wrapperTmp, $wrapperTmpPdb)) {
                    if (Test-Path -LiteralPath $tmp -PathType Leaf) {
                        Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
                    }
                }
            }
        }
        $wrapperResolved = (Resolve-Path -LiteralPath $wrapperExe).Path
        [Environment]::SetEnvironmentVariable('RUSTC_WRAPPER', $wrapperResolved)
        $setRustcWrapper = $true
        Write-Host "share-generics: mode=on wrapper=$wrapperResolved"
    }
    $parts = $Cargo -split ' '
    $targetArgs = @('--target', $triple)
    if ($Package -eq 'opencode-desktop') {
        # Omit the default `stories` feature (storybook UI) from shipped release builds while
        # keeping every other default feature and any caller-supplied `-Features` (for example
        # `alloc-sites`, `frame-profile`, or opting back into `stories`).
        $merged = [System.Collections.Generic.List[string]]::new()
        foreach ($feat in @('embed-plugins', 'knobs', 'office', 'perf-monitor') + @($Features -split '[,\s]+' | Where-Object { $_ })) {
            if (-not $merged.Contains($feat)) { $merged.Add($feat) }
        }
        $featureArgs = @('--no-default-features', '--features', ($merged -join ','))
    } else {
        # `opencode-desktop-library` declares no `[features]` of its own; its `Cargo.toml`
        # already selects `opencode-desktop` without `stories`.
        $featureArgs = if ($Features) { @('--features', $Features) } else { @() }
    }
    [string[]]$profileArgs = @(if ($Profile -eq 'release') { '--release' } else { '--profile', $Profile })
    & $parts[0] @($parts | Select-Object -Skip 1) build @profileArgs -p $Package @targetArgs @featureArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build $($profileArgs -join ' ') failed" }
} finally {
    [Environment]::SetEnvironmentVariable($name, $before)
    if ($setEncodedRustflags) {
        if (-not $hadEncodedRustflags) {
            Remove-Item -LiteralPath 'Env:CARGO_ENCODED_RUSTFLAGS' -ErrorAction SilentlyContinue
        } else {
            [Environment]::SetEnvironmentVariable('CARGO_ENCODED_RUSTFLAGS', $prevEncodedRustflags)
        }
    }
    if ($setRustflags) {
        if (-not $hadRustflags) {
            Remove-Item -LiteralPath 'Env:RUSTFLAGS' -ErrorAction SilentlyContinue
        } else {
            [Environment]::SetEnvironmentVariable('RUSTFLAGS', $prevRustflags)
        }
    }
    if ($setRustcWrapper) {
        if ($null -eq $prevRustcWrapper) {
            Remove-Item Env:RUSTC_WRAPPER -ErrorAction SilentlyContinue
        } else {
            [Environment]::SetEnvironmentVariable('RUSTC_WRAPPER', $prevRustcWrapper)
        }
    }
}
