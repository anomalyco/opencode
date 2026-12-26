# Makes a Windows release build's profile-guided optimisation profile (`<target>.profdata` and its
# stamp `<target>.txt`), from a training run of the app as it ships:
#
#   1. builds the instrumented binary for the named target (`--target <triple>` keeps build scripts
#      and proc macros uninstrumented):
#        - `-Layout dll` (default, shipped Windows layout): instruments ONLY `opencode-desktop-library`
#          (`opencode-desktop.dll`, with `OPENCODE_RUNE_BUNDLE_ASSETS=1` and externalized `i18n/`),
#          builds `opencode-desktop-thin` (`opencode-desktop.exe`) uninstrumented, and stages them
#          together in a fresh run folder;
#        - `-Layout one-file`: retains the standalone `opencode-desktop.exe` training build;
#   2. runs `-Train` inside a fresh sealed root as `<Train> --exe <staged exe> --raw <folder>` with
#      `LLVM_PROFILE_FILE=<raw>\train-%m-%p.profraw` pre-populated (training commands running
#      multiple cases should set `LLVM_PROFILE_FILE=<raw>\<case>-%m-%p.profraw` and exit normally so
#      LLVM flushes counts via `launch::write_profile`);
#   3. validates every `.profraw` is non-empty, merges with `llvm-profdata merge --sparse`, proves
#      the merged profile carries real `opencode_desktop` counts from the DLL (not just the loader),
#      computes exact matched/total function coverage against the instrumented PE binary, and writes
#      the profile + stamp.
#
#   pwsh apps/desktop/scripts/pgo.ps1 -Train "<command>" [-Target <triple>] [-Cargo <command>]
#        [-Layout dll|one-file] [-OutProfile <path>] [-OutStamp <path>]
#        [-CoverageReport <path>] [-RawDir <dir>] [-KeepStage]
#
# Pass `-OutProfile <candidate.profdata>` to stage a candidate profile for A/B testing via
# `package.ps1 -PgoProfile <candidate.profdata>` without overwriting `apps/desktop/pgo/`.
# What the training covers and how to refresh the profile: apps/desktop/pgo/README.md.
param(
    [Parameter(Mandatory)] [string] $Train,
    [string] $Target = '',
    [string] $Cargo = 'cargo',
    [ValidateSet('dll', 'one-file')] [string] $Layout = 'dll',
    [string] $OutProfile = '',
    [string] $OutStamp = '',
    [string] $CoverageReport = '',
    [string] $RawDir = '',
    [switch] $KeepStage
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
$hostTriple = ((rustc -vV | Select-String '^host: ').Line -replace '^host: ', '').Trim()
$triple = if ($Target) { $Target } else { $hostTriple }
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }

$profdata = if ($env:LLVM_PROFDATA -and (Test-Path -LiteralPath $env:LLVM_PROFDATA -PathType Leaf)) {
    $env:LLVM_PROFDATA
} else {
    $sysroot = (rustc --print sysroot).Trim()
    Join-Path $sysroot "lib/rustlib/$hostTriple/bin/llvm-profdata.exe"
}
if (-not (Test-Path -LiteralPath $profdata -PathType Leaf)) {
    rustup component add llvm-tools | Out-Null
    if (-not (Test-Path -LiteralPath $profdata -PathType Leaf)) { throw "no llvm-profdata at $profdata" }
}

$out = if ($OutProfile) {
    if ([IO.Path]::IsPathRooted($OutProfile)) { $OutProfile } else { Join-Path (Get-Location).Path $OutProfile }
} else {
    Join-Path $root "apps/desktop/pgo/$triple.profdata"
}
$stamp = if ($OutStamp) {
    if ([IO.Path]::IsPathRooted($OutStamp)) { $OutStamp } else { Join-Path (Get-Location).Path $OutStamp }
} else {
    [IO.Path]::ChangeExtension($out, '.txt')
}
New-Item -ItemType Directory -Force (Split-Path -Parent $out) | Out-Null
New-Item -ItemType Directory -Force (Split-Path -Parent $stamp) | Out-Null

$runId = [guid]::NewGuid().ToString('N').Substring(0, 12)
$runRoot = Join-Path $targetDir "pgo-runs/$triple-$Layout-$runId"
$raw = if ($RawDir) {
    if ([IO.Path]::IsPathRooted($RawDir)) { $RawDir } else { Join-Path (Get-Location).Path $RawDir }
} else {
    Join-Path $runRoot 'raw'
}
$sealedRoot = Join-Path $runRoot 'sealed'
$stageDir = Join-Path $runRoot 'stage'

Remove-Item -Recurse -Force $runRoot -ErrorAction SilentlyContinue
if ($RawDir -and (Test-Path -LiteralPath $raw -PathType Container)) {
    # Never delete unrelated files in a caller-supplied -RawDir; clear only stale .profraw files.
    Get-ChildItem -LiteralPath $raw -Filter '*.profraw' -File -ErrorAction SilentlyContinue | Remove-Item -Force
}
New-Item -ItemType Directory -Force $raw, $sealedRoot | Out-Null
foreach ($sub in 'home', 'tmp', 'xdg/config/opencode', 'xdg/state', 'xdg/data', 'xdg/cache') {
    New-Item -ItemType Directory -Force (Join-Path $sealedRoot $sub) | Out-Null
}

function Invoke-Cargo([string[]] $Arguments) {
    $parts = $Cargo -split ' '
    & $parts[0] @($parts | Select-Object -Skip 1) @Arguments
    if ($LASTEXITCODE -ne 0) { throw "cargo $($Arguments -join ' ') failed" }
}

# Build the instrumented app for the chosen layout. Clear any PGO-off/override env vars from the
# caller's shell so the instrumented build is deterministic.
$savedBuildEnv = @{}
foreach ($k in @('OPENCODE_NO_PGO', 'OPENCODE_RUNE_PGO_USE', 'OPENCODE_RUNE_PGO_PROFILE', 'OPENCODE_RUNE_PGO_STAMP', 'OPENCODE_RUNE_BUNDLE_ASSETS')) {
    $savedBuildEnv[$k] = [Environment]::GetEnvironmentVariable($k)
    [Environment]::SetEnvironmentVariable($k, $null)
}

$appBin = Join-Path $targetDir "$triple/release"
try {
    if ($Layout -eq 'dll') {
        # Match apps/installer/scripts/package.ps1: externalize non-English locales into i18n/ beside
        # opencode-desktop.exe so opencode-desktop.dll carries the exact shipped asset/codegen layout.
        $env:OPENCODE_RUNE_BUNDLE_ASSETS = '1'
        & (Join-Path $root 'apps/desktop/scripts/release.ps1') -Target $triple -Cargo $Cargo -Package opencode-desktop-library -Instrument
        if ($LASTEXITCODE -ne 0) { throw 'the instrumented DLL build failed' }
        # Build the thin loader WITHOUT instrumentation so only opencode-desktop.dll writes counts.
        Invoke-Cargo @('build', '--release', '--target', $triple, '-p', 'opencode-desktop-thin')

        New-Item -ItemType Directory -Force $stageDir | Out-Null
        $exe = Join-Path $stageDir 'opencode-desktop.exe'
        $dll = Join-Path $stageDir 'opencode-desktop.dll'
        Copy-Item -LiteralPath (Join-Path $appBin 'opencode-desktop-thin.exe') -Destination $exe -Force
        Copy-Item -LiteralPath (Join-Path $appBin 'opencode_desktop_app.dll') -Destination $dll -Force
        $i18nSrc = Join-Path $appBin 'i18n'
        if (-not (Test-Path -LiteralPath $i18nSrc -PathType Container)) {
            throw "no language files in $i18nSrc"
        }
        Copy-Item -LiteralPath $i18nSrc -Destination (Join-Path $stageDir 'i18n') -Recurse -Force
        $catalogsSrc = Join-Path $appBin 'plugin-catalogs'
        if (-not (Test-Path -LiteralPath $catalogsSrc -PathType Container)) {
            throw "no plugin catalogs in $catalogsSrc"
        }
        Copy-Item -LiteralPath $catalogsSrc -Destination (Join-Path $stageDir 'plugin-catalogs') -Recurse -Force
        Copy-Item -LiteralPath (Join-Path $root 'apps/desktop/assets/icon-dev/art-512.png') -Destination (Join-Path $stageDir 'notification-icon.png') -Force
        Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination (Join-Path $stageDir 'LICENSE') -Force
        Copy-Item -LiteralPath (Join-Path $root 'THIRD_PARTY_NOTICES.md') -Destination (Join-Path $stageDir 'THIRD_PARTY_NOTICES.md') -Force
        $instrumentedBinary = $dll
    } else {
        & (Join-Path $root 'apps/desktop/scripts/release.ps1') -Target $triple -Cargo $Cargo -Package opencode-desktop -Instrument
        if ($LASTEXITCODE -ne 0) { throw 'the instrumented one-file build failed' }
        $exe = Join-Path $appBin 'opencode-desktop.exe'
        $instrumentedBinary = $exe
    }
} finally {
    foreach ($k in $savedBuildEnv.Keys) {
        [Environment]::SetEnvironmentVariable($k, $savedBuildEnv[$k])
    }
}

# Run the training command in a fresh sealed root. `%m` prevents module collisions across DLLs and
# `%p` separates processes.
$trainEnv = @{
    LLVM_PROFILE_FILE                     = Join-Path $raw 'train-%m-%p.profraw'
    RUNE_DIRS_ROOT                        = $sealedRoot
    OPENCODE_RUNE_HOME                    = $sealedRoot
    OPENCODE_RUNE_OTEL                    = '0'
    OPENCODE_RUNE_HOLD_UPDATER_DORMANT    = '1'
    OPENCODE_RUNE_PGO_LAYOUT              = $Layout
    OPENCODE_RUNE_PGO_INSTRUMENTED_BINARY = $instrumentedBinary
}
$savedTrainEnv = @{}
foreach ($k in $trainEnv.Keys) {
    $savedTrainEnv[$k] = [Environment]::GetEnvironmentVariable($k)
    [Environment]::SetEnvironmentVariable($k, $trainEnv[$k])
}
try {
    $command = $Train -split ' '
    & $command[0] @($command | Select-Object -Skip 1) --exe $exe --raw $raw
    if ($LASTEXITCODE -ne 0) { throw 'the training run failed' }
} finally {
    foreach ($k in $savedTrainEnv.Keys) {
        [Environment]::SetEnvironmentVariable($k, $savedTrainEnv[$k])
    }
}

$files = @(Get-ChildItem -LiteralPath $raw -Filter '*.profraw' -File)
if (-not $files) { throw "the training run wrote no .profraw into $raw" }
# An empty file is a process that ended without writing its counts (launch::write_profile is how a
# fast exit writes them).
$empty = @($files | Where-Object Length -eq 0)
if ($empty) { throw "$($empty.Count) of $($files.Count) processes wrote no counts: $($empty.Name -join ', ')" }

& $profdata merge --sparse -o $out @($files.FullName)
if ($LASTEXITCODE -ne 0) { throw 'llvm-profdata merge failed' }

$showLines = @(& $profdata show $out)
if ($LASTEXITCODE -ne 0) { throw 'llvm-profdata show failed' }
$summaryLine = ($showLines | Select-String '^Total functions:' | Select-Object -First 1).Line
if ("$summaryLine" -notmatch '^Total functions:\s*([1-9]\d*)') { throw "the profile holds no function: $summaryLine" }
$totalFunctions = [int]$Matches[1]
$maxFnLine = ($showLines | Select-String '^Maximum function count:' | Select-Object -First 1).Line
$maxFnCount = if ("$maxFnLine" -match '^Maximum function count:\s*(\d+)') { [int64]$Matches[1] } else { 0 }
if ($maxFnCount -le 0) { throw "the profile has zero execution counts: $maxFnLine" }

# Prove the flushed profile carries real app functions from the instrumented DLL (not only a stub
# or thin loader: opencode-desktop-thin does not depend on opencode_desktop).
$appShowLines = @(& $profdata show --function=opencode_desktop $out)
if ($LASTEXITCODE -ne 0) { throw 'llvm-profdata show --function=opencode_desktop failed' }
$appShownLine = ($appShowLines | Select-String '^Functions shown:' | Select-Object -First 1).Line
$appFunctionsShown = if ("$appShownLine" -match '^Functions shown:\s*(\d+)') { [int]$Matches[1] } else { 0 }
if ($appFunctionsShown -le 0) {
    throw "profile contains no opencode_desktop functions: $instrumentedBinary did not flush counts into $raw"
}

# Compute exact matched/total function coverage against the instrumented PE binary when bun or node
# is available (`scripts/pgo-rekey.mjs` dispatches by PE magic, so it reads `.dll` and `.exe`).
$coverage = $null
$reportPath = if ($CoverageReport) {
    if ([IO.Path]::IsPathRooted($CoverageReport)) { $CoverageReport } else { Join-Path (Get-Location).Path $CoverageReport }
} else {
    Join-Path $runRoot 'coverage.json'
}
$js = (Get-Command bun -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
if (-not $js) { $js = (Get-Command node -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source }
$rekeyScript = Join-Path $root 'scripts/pgo-rekey.mjs'
if ($js -and (Test-Path -LiteralPath $rekeyScript -PathType Leaf)) {
    New-Item -ItemType Directory -Force (Split-Path -Parent $reportPath) | Out-Null
    $verifyOut = Join-Path $runRoot 'verify-rekey.profdata'
    $prevLlvmTool = $env:LLVM_PROFDATA
    $env:LLVM_PROFDATA = $profdata
    try {
        & $js $rekeyScript --counts $out --names $instrumentedBinary --out $verifyOut --report $reportPath --min-kept 0 | Out-Null
        if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $reportPath -PathType Leaf)) {
            $coverage = Get-Content -Raw -LiteralPath $reportPath | ConvertFrom-Json
        }
    } finally {
        if ($null -eq $prevLlvmTool) {
            Remove-Item Env:LLVM_PROFDATA -ErrorAction SilentlyContinue
        } else {
            $env:LLVM_PROFDATA = $prevLlvmTool
        }
        Remove-Item -Force $verifyOut -ErrorAction SilentlyContinue
    }
}

$runeLock = @([regex]::Matches((Get-Content (Join-Path $root 'Cargo.lock') -Raw), 'anomalyco/rune\?rev=([0-9a-f]{40})') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
$rune = if ($runeLock.Count -eq 1) {
    $runeLock[0]
} else {
    (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^rune = .*rev = "([0-9a-f]+)"').Matches[0].Groups[1].Value
}

$commit = (git -C $root rev-parse HEAD).Trim()
$lines = @(
    "commit $commit"
    "rune $rune"
    "rustc $((rustc -V).Trim())"
    "target $triple"
    "layout $Layout"
    "processes $($files.Count)"
    $summaryLine.Trim()
    if ($maxFnLine) { $maxFnLine.Trim() }
    if ($coverage -and $coverage.new_build_functions -gt 0) {
        $pct = [math]::Round(($coverage.kept / $coverage.new_build_functions) * 100.0, 2)
        "matched_functions $($coverage.kept) / $($coverage.new_build_functions) (${pct}%, app_functions=$appFunctionsShown, renamed=$($coverage.renamed), code_changed=$($coverage.code_changed), missing=$($coverage.no_such_function))"
    } else {
        "matched_functions $totalFunctions (app_functions=$appFunctionsShown)"
    }
)
[IO.File]::WriteAllText($stamp, ($lines -join "`n") + "`n")

if (-not $KeepStage) {
    Remove-Item -Recurse -Force $stageDir, $sealedRoot -ErrorAction SilentlyContinue
    if (-not $RawDir) { Remove-Item -Recurse -Force $raw -ErrorAction SilentlyContinue }
    if ((Test-Path -LiteralPath $runRoot -PathType Container) -and @(Get-ChildItem -LiteralPath $runRoot -Force -ErrorAction SilentlyContinue).Count -eq 0) {
        Remove-Item -Force $runRoot -ErrorAction SilentlyContinue
    }
}

$coverageSummary = if ($coverage -and $coverage.new_build_functions -gt 0) {
    $pct = [math]::Round(($coverage.kept / $coverage.new_build_functions) * 100.0, 2)
    ", matched $($coverage.kept)/$($coverage.new_build_functions) (${pct}% of $Layout binary, app_functions=$appFunctionsShown)"
} else {
    ", app_functions=$appFunctionsShown"
}
'{0}: {1:N0} bytes, layout={2}, {3} processes, {4}{5}' -f $out, (Get-Item $out).Length, $Layout, $files.Count, $summaryLine.Trim(), $coverageSummary
