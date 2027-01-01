# Builds OpenCode (Rune)'s Windows artifacts into -Out:
#
#   OpenCode-Rune-<version>-windows-<arch>.tar.zst    the install folder (opencode-desktop.exe, opencode-desktop.dll,
#                                                     i18n/ non-English locales, plugin-catalogs/, the toasts' icon, the licences), the updater's windows-<arch>-zst target
#   OpenCode-Rune-<version>-windows-<arch>.zip        legacy DEFLATE zip of the same folder (windows-<arch> target)
#   OpenCode-Rune-<version>-windows-<arch>-setup.exe  the setup, with the .tar.zst payload embedded
#
#   pwsh apps/installer/scripts/package.ps1 -Out <folder> [-Profile release|dev] [-Arch x64|arm64]
#        [-Cargo <command>] [-Payload <archive>] [-NoPgo] [-StaleProfileOk]
#        [-PgoTrain dll|one-file] [-PgoProfile <path>] [-PgoStamp <path>] [-PgoRawDir <dir>]
#        [-StageOnly]
#
# -Arch defaults to this machine's. Another arch cross-builds (`--target`), and the app's
# `--version` check is skipped, because this machine can't run it.
#
# -Payload builds only the setup, around an archive (.tar.zst or .zip) built before: the release
# workflow's package-windows job wraps the .tar.zst of the install folder that sign-windows signed,
# so the setup installs the same signed files the updater downloads. It writes the setup alone.
#
# PGO A/B & training options (forwarded to apps/desktop/scripts/release.ps1):
#   -NoPgo / OPENCODE_NO_PGO=1 / OPENCODE_RUNE_PGO_USE=0
#       Builds the exact same thin loader + DLL layout with PGO disabled (A/B off control).
#   -PgoProfile <path> / OPENCODE_RUNE_PGO_PROFILE (and optional -PgoStamp / OPENCODE_RUNE_PGO_STAMP)
#       Applies an explicit local candidate `.profdata` without modifying `apps/desktop/pgo/`.
#   -PgoTrain dll|one-file (or OPENCODE_RUNE_PGO_TRAIN_LAYOUT=dll with OPENCODE_RUNE_PGO_GENERATE=1)
#       `dll`: instruments only `opencode-desktop-library` (`opencode-desktop.dll`) while keeping
#       `opencode-desktop-thin` (`opencode-desktop.exe`) uninstrumented, matching the shipped layout.
#       `one-file`: retains the existing standalone `opencode-desktop.exe` training mode.
#       Never distribute or install training artifacts.
#   -StageOnly
#       Leaves the staged install folder in `<Out>\stage` and skips creating `.zip`, `.tar.zst`,
#       and `setup.exe` (intended for local training or local A/B runs).
#
# Environment, as the macOS build reads it (every artifact of a build gets the same):
#   OPENCODE_RUNE_VERSION, OPENCODE_RUNE_BUILD_CHANNEL   required; `opencode-desktop --version` must report them
#   OPENCODE_RUNE_WINDOW_TITLE                           default "OpenCode" on stable, "OpenCode Dev" on dev/other
#   OPENCODE_RUNE_BUNDLE_ID                              default "ai.opencode.desktop" on stable, "ai.opencode.desktop.dev" on dev, "ai.opencode.desktop.local" on other
#   OPENCODE_RUNE_URL_SCHEME                             default "opencode" on stable/dev, "opencode-local" on other
#
# -Cargo runs cargo another way, such as a build throttle ("pwsh tools/cargo.ps1 +1.99.1").
#
# .github/workflows/release.yml runs this script in build-windows (x64 and arm64;
# the unsigned setups go to the rolling GitHub pre-release), signs the install folder through
# Azure Artifact Signing, runs it again with -Payload around the signed .tar.zst, signs that setup,
# and publishes the .tar.zst as windows-<arch>-zst, legacy .zip as windows-<arch>, and setup as
# windows-<arch>-setup.
param(
    [Parameter(Mandatory)] [string] $Out,
    [ValidateSet('release', 'release-thin', 'dev')] [string] $Profile = 'release',
    [ValidateSet('', 'x64', 'arm64')] [string] $Arch = '',
    [string] $Cargo = 'cargo',
    [string] $Payload = '',
    [switch] $NoPgo,
    [switch] $StaleProfileOk,
    [ValidateSet('', 'dll', 'one-file')] [string] $PgoTrain = '',
    [string] $PgoProfile = '',
    [string] $PgoStamp = '',
    [string] $PgoRawDir = '',
    [switch] $StageOnly
)
$ErrorActionPreference = 'Stop'

$version = $env:OPENCODE_RUNE_VERSION
$channel = $env:OPENCODE_RUNE_BUILD_CHANNEL
if (-not $version -or -not $channel) { throw 'Set OPENCODE_RUNE_VERSION and OPENCODE_RUNE_BUILD_CHANNEL.' }
if ($StageOnly -and $Payload) { throw 'Cannot combine -StageOnly with -Payload.' }
$root = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$hostArch = if ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq 'Arm64') { 'arm64' } else { 'x64' }
if (-not $Arch) { $Arch = $hostArch }
$cross = $Arch -ne $hostArch
$triple = @{ x64 = 'x86_64-pc-windows-msvc'; arm64 = 'aarch64-pc-windows-msvc' }[$Arch]
if ($cross) { $target = Join-Path $target $triple }
$isRelease = $Profile -in @('release', 'release-thin')
$profileDir = switch ($Profile) { 'release' { 'release' } 'release-thin' { 'release-thin' } default { 'debug' } }
[string[]]$profileFlags = @(switch ($Profile) { 'release' { '--release' } 'release-thin' { '--profile', 'release-thin' } default { } })
$bin = Join-Path $target $profileDir
[string[]]$flags = $profileFlags + @(if ($cross) { '--target', $triple })
$stem = "OpenCode-Rune-$version-windows-$Arch"
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path

function Invoke-Cargo([string[]] $Arguments) {
    $parts = $Cargo -split ' '
    & $parts[0] @($parts | Select-Object -Skip 1) @Arguments
    if ($LASTEXITCODE -ne 0) { throw "cargo $($Arguments -join ' ') failed" }
}

if ($Payload) {
    $embed = (Resolve-Path $Payload).Path
} else {
    $envTrainLayout = if ($env:OPENCODE_RUNE_PGO_TRAIN_LAYOUT) { $env:OPENCODE_RUNE_PGO_TRAIN_LAYOUT.Trim().ToLowerInvariant() } else { '' }
    if ($envTrainLayout -and $envTrainLayout -notin @('dll', 'one-file')) {
        throw "Invalid OPENCODE_RUNE_PGO_TRAIN_LAYOUT '$envTrainLayout' (expected 'dll' or 'one-file')."
    }
    $trainLayout = if ($PgoTrain) { $PgoTrain } else { $envTrainLayout }
    $isTrain = [bool]$PgoTrain -or $env:OPENCODE_RUNE_PGO_GENERATE -eq '1' -or $env:GITHUB_HEAD_REF -match '^pgo-train/'
    $wantNoPgo = $NoPgo -or $env:OPENCODE_NO_PGO -eq '1' -or $env:OPENCODE_RUNE_PGO_USE -eq '0' -or $env:GITHUB_HEAD_REF -match 'no-profile'
    $wantOneFile = $env:OPENCODE_RUNE_ONE_FILE -eq '1' -or $env:GITHUB_HEAD_REF -match 'one-file'

    if (-not $isRelease -and ($PgoTrain -or $NoPgo -or $PgoProfile -or $PgoStamp)) {
        throw "PGO switches (-PgoTrain, -NoPgo, -PgoProfile, -PgoStamp) require -Profile release or release-thin (got -Profile $Profile)."
    }
    if ($isTrain -and $wantNoPgo) {
        throw 'Cannot combine PGO training (-PgoTrain / OPENCODE_RUNE_PGO_GENERATE=1) with PGO-off (-NoPgo / OPENCODE_NO_PGO=1 / OPENCODE_RUNE_PGO_USE=0).'
    }
    if ($trainLayout -eq 'dll' -and $wantOneFile) {
        throw 'Cannot combine DLL PGO training (-PgoTrain dll) with one-file layout (OPENCODE_RUNE_ONE_FILE=1).'
    }
    if ($isTrain -and $channel -in @('release', 'stable')) {
        throw "Refusing to build an instrumented PGO training artifact on channel '$channel'."
    }
    if ($isTrain) {
        Write-Warning 'Building an instrumented PGO training artifact: use for training only, never distribute or install.'
    }

    # Externalize non-English locales into i18n/ and built-in plugin catalogs into plugin-catalogs/
    # beside opencode-desktop.exe (crates/opencode-i18n/build.rs, apps/desktop/build.rs) so
    # opencode-desktop.dll embeds English only while keeping fonts embedded. Local `cargo run`
    # leaves this unset and keeps all locales and catalogs embedded.
    $prevBundleAssets = $env:OPENCODE_RUNE_BUNDLE_ASSETS
    $env:OPENCODE_RUNE_BUNDLE_ASSETS = '1'
    try {
        # A release app is the shipped build: its profile-guided optimisation profile comes with it.
        if ($isRelease) {
            # A pull request from a branch with "symbols" in its name (or OPENCODE_RUNE_SYMBOLS=1) builds
            # the shipped code with line tables and leaves its PDB in -Out, for profilers that name the
            # source (perf/README.md). Only the debug directory of the exe differs from a build without:
            # release.ps1 asks for the line tables, in a way that keeps every symbol's name.
            $symbols = $env:OPENCODE_RUNE_SYMBOLS -eq '1' -or $env:GITHUB_HEAD_REF -match 'symbols'
            # The shipped app is two files: a thin opencode-desktop.exe (apps/desktop-thin) that loads the
            # app from opencode-desktop.dll beside it (apps/desktop-library: the same code, allocator and
            # profile as the one-file exe). Windows Defender checks a new exe before its first process
            # exists at 30-36 ms per MiB of the exe, and does not check a library that way
            # (apps/desktop-thin/src/main.rs has the numbers).
            #
            # For PGO training: `-PgoTrain dll` (or `OPENCODE_RUNE_PGO_TRAIN_LAYOUT=dll`) instruments
            # only `opencode-desktop-library` (`opencode-desktop.dll`) while building `opencode-desktop-thin`
            # uninstrumented so training exercises the shipped DLL layout. Legacy `pgo-train/` branches
            # and `-PgoTrain one-file` retain the standalone one-file training mode; `one-file` branches
            # (or OPENCODE_RUNE_ONE_FILE=1) keep the one-file timing build.
            if ($isTrain) {
                $thin = ($trainLayout -eq 'dll')
            } else {
                $thin = -not $wantOneFile
            }
            $releaseParams = @{
                Cargo   = $Cargo
                Target  = $triple
                Package = if ($thin) { 'opencode-desktop-library' } else { 'opencode-desktop' }
                Profile = $Profile
            }
            if ($NoPgo) { $releaseParams.NoPgo = $true }
            if ($StaleProfileOk) { $releaseParams.StaleProfileOk = $true }
            if ($PgoTrain) { $releaseParams.Instrument = $true }
            if ($PgoProfile) { $releaseParams.PgoProfile = $PgoProfile }
            if ($PgoStamp) { $releaseParams.PgoStamp = $PgoStamp }
            if ($PgoRawDir) { $releaseParams.PgoRawDir = $PgoRawDir }
            & (Join-Path $root 'apps/desktop/scripts/release.ps1') @releaseParams
            if ($LASTEXITCODE -ne 0) { throw 'the release build failed' }
            # Always build the thin loader cleanly without PGO instrumentation (`release.ps1` restores
            # CARGO_TARGET_<TRIPLE>_RUSTFLAGS in its finally block).
            if ($thin) { Invoke-Cargo (@('build') + $profileFlags + @('-p', 'opencode-desktop-thin', '--target', $triple)) }
            # release.ps1 always names the target, so the app is under target/<triple>/ even when native.
            $appBin = if ($cross) { $bin } else { Join-Path $target "$triple/$profileDir" }
        } else {
            $thin = $false
            Invoke-Cargo (@('build', '-p', 'opencode-desktop') + $flags)
            $appBin = $bin
        }
    } finally {
        if ($null -eq $prevBundleAssets) {
            Remove-Item Env:OPENCODE_RUNE_BUNDLE_ASSETS -ErrorAction SilentlyContinue
        } else {
            $env:OPENCODE_RUNE_BUNDLE_ASSETS = $prevBundleAssets
        }
    }

    # The install folder: the app, its external non-English locales, and its toasts' icon, which
    # the setup registers from there (`win_install::register`). The browser engine downloads in the background.
    $stage = Join-Path $Out 'stage'
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
    New-Item -ItemType Directory $stage | Out-Null
    $exe = Join-Path $stage 'opencode-desktop.exe'
    if ($thin) {
        Copy-Item (Join-Path $appBin 'opencode-desktop-thin.exe') $exe
        Copy-Item (Join-Path $appBin 'opencode_desktop_app.dll') (Join-Path $stage 'opencode-desktop.dll')
    } else {
        Copy-Item (Join-Path $appBin 'opencode-desktop.exe') $exe
    }
    # Every language but English: opencode-i18n's build script wrote `<id>.txt` and `<id>.spans`
    # beside the built binary (`crates/opencode-i18n/build.rs`).
    $i18nSrc = Join-Path $appBin 'i18n'
    if (-not (Test-Path -LiteralPath $i18nSrc -PathType Container)) {
        throw "no language files in $i18nSrc"
    }
    $i18nDst = Join-Path $stage 'i18n'
    Copy-Item -LiteralPath $i18nSrc -Destination $i18nDst -Recurse
    $localeManifest = Get-Content -LiteralPath (Join-Path $root 'crates/opencode-i18n/locales/locales.json') -Raw | ConvertFrom-Json
    $expectedIds = @($localeManifest.locales | ForEach-Object { $_.id } | Where-Object { $_ -ne 'en' })
    if ($expectedIds.Count -eq 0) {
        throw 'crates/opencode-i18n/locales/locales.json lists no non-English locales'
    }
    $expectedFiles = @($expectedIds | ForEach-Object { "$_.txt"; "$_.spans" } | Sort-Object -Unique)
    $unexpectedDirs = @(Get-ChildItem -LiteralPath $i18nDst -Directory | ForEach-Object Name)
    if ($unexpectedDirs.Count -gt 0) {
        throw "unexpected subdirectories in ${i18nDst}: $($unexpectedDirs -join ', ')"
    }
    $actualItems = @(Get-ChildItem -LiteralPath $i18nDst -File)
    $actualFiles = @($actualItems | ForEach-Object Name | Sort-Object)
    $missing = @($expectedFiles | Where-Object { $_ -cnotin $actualFiles })
    $extra = @($actualFiles | Where-Object { $_ -cnotin $expectedFiles })
    if ($missing.Count -gt 0 -or $extra.Count -gt 0) {
        throw "language files in $i18nSrc do not match locales.json (missing: [$($missing -join ', ')]; extra: [$($extra -join ', ')])"
    }
    $emptySpans = @($actualItems | Where-Object { $_.Extension -eq '.spans' -and $_.Length -eq 0 } | ForEach-Object Name)
    if ($emptySpans.Count -gt 0) {
        throw "zero-byte span tables in ${i18nDst}: $($emptySpans -join ', ')"
    }
    $isPackaged = $channel -cne 'local' -or $env:OPENCODE_RUNE_PACKAGED -eq '1'
    $catalogsRequired = $isPackaged -or $env:OPENCODE_RUNE_EMBED_PLUGINS -eq '1' -or ($isRelease -and $env:OPENCODE_RUNE_DISK_BUILTINS -ne '1')
    if ($catalogsRequired) {
        # Multi-language built-in plugin catalogs written beside the binary by
        # `apps/desktop/embed_plugins.rs` (English stays embedded as fallback).
        $catalogsSrc = Join-Path $appBin 'plugin-catalogs'
        if (-not (Test-Path -LiteralPath $catalogsSrc -PathType Container)) {
            throw "no plugin catalogs in $catalogsSrc"
        }
        $catalogsDst = Join-Path $stage 'plugin-catalogs'
        Copy-Item -LiteralPath $catalogsSrc -Destination $catalogsDst -Recurse
        $expectedCatalogs = @(
            Get-ChildItem -LiteralPath (Join-Path $root 'plugins') -Directory | ForEach-Object {
                $pluginDir = $_.FullName
                if (-not (Test-Path -LiteralPath (Join-Path $pluginDir 'plugin.toml') -PathType Leaf)) { return }
                $localeFiles = @()
                foreach ($sub in @('locales', 'locales/fill')) {
                    $ld = Join-Path $pluginDir $sub
                    if (Test-Path -LiteralPath $ld -PathType Container) {
                        $localeFiles += @(Get-ChildItem -LiteralPath $ld -File | Where-Object { $_.Extension -ceq '.json' -and $_.Name -cne 'en.json' })
                    }
                }
                if ($localeFiles.Count -gt 0) { "$($_.Name).bin" }
            } | Sort-Object -Unique
        )
        if ($expectedCatalogs.Count -eq 0) {
            throw 'plugins/ contains no built-in plugins with non-English locales'
        }
        $unexpectedCatalogDirs = @(Get-ChildItem -LiteralPath $catalogsDst -Directory | ForEach-Object Name)
        if ($unexpectedCatalogDirs.Count -gt 0) {
            throw "unexpected subdirectories in ${catalogsDst}: $($unexpectedCatalogDirs -join ', ')"
        }
        $actualCatalogItems = @(Get-ChildItem -LiteralPath $catalogsDst -File)
        $actualCatalogFiles = @($actualCatalogItems | ForEach-Object Name | Sort-Object)
        $missingCatalogs = @($expectedCatalogs | Where-Object { $_ -cnotin $actualCatalogFiles })
        $extraCatalogs = @($actualCatalogFiles | Where-Object { $_ -cnotin $expectedCatalogs })
        if ($missingCatalogs.Count -gt 0 -or $extraCatalogs.Count -gt 0) {
            throw "plugin catalogs in $catalogsSrc do not match plugins/*/locales (missing: [$($missingCatalogs -join ', ')]; extra: [$($extraCatalogs -join ', ')])"
        }
        $emptyCatalogs = @($actualCatalogItems | Where-Object { $_.Length -eq 0 } | ForEach-Object Name)
        if ($emptyCatalogs.Count -gt 0) {
            throw "zero-byte plugin catalogs in ${catalogsDst}: $($emptyCatalogs -join ', ')"
        }
    }
    if (-not $cross) {
        # Redirect any raw profile emitted by the `--version` smoke check of an instrumented build
        # into a throwaway folder so it never pollutes a training raw directory.
        $prevLlvmProfile = $env:LLVM_PROFILE_FILE
        $smokeRaw = if ($isTrain) { Join-Path $env:TEMP ("opencode-pgo-version-" + [guid]::NewGuid().ToString('N')) } else { '' }
        try {
            if ($smokeRaw) {
                New-Item -ItemType Directory -Force $smokeRaw | Out-Null
                $env:LLVM_PROFILE_FILE = Join-Path $smokeRaw 'version-%m-%p.profraw'
            }
            $reported = (& $exe --version | Out-String).Trim()
        } finally {
            if ($null -eq $prevLlvmProfile) {
                Remove-Item Env:LLVM_PROFILE_FILE -ErrorAction SilentlyContinue
            } else {
                $env:LLVM_PROFILE_FILE = $prevLlvmProfile
            }
            if ($smokeRaw) { Remove-Item -Recurse -Force $smokeRaw -ErrorAction SilentlyContinue }
        }
        if ($reported -ne "opencode-rune $version ($channel)") { throw "opencode-desktop --version reported '$reported', expected 'opencode-rune $version ($channel)'" }
    }
    if ($env:OPENCODE_RUNE_BUNDLE_CLI -ne '0') {
        $js = if (Get-Command bun -ErrorAction SilentlyContinue) { 'bun' } elseif (Get-Command node -ErrorAction SilentlyContinue) { 'node' } else { throw 'Need bun or node on PATH to fetch bundled opencode-cli.' }
        & $js (Join-Path $root 'scripts/fetch-cli.mjs') --target "windows-$Arch" --dest $stage --channel $channel
        if ($LASTEXITCODE -ne 0) { throw 'fetching bundled opencode-cli failed' }
    }
    $toastIcon = if ($channel -eq 'stable') { 'apps/desktop/assets/icon-prod/art-512.png' } else { 'apps/desktop/assets/icon-dev/art-512.png' }
    Copy-Item (Join-Path $root $toastIcon) (Join-Path $stage 'notification-icon.png')
    Copy-Item (Join-Path $root 'LICENSE') (Join-Path $stage 'LICENSE')
    Copy-Item (Join-Path $root 'THIRD_PARTY_NOTICES.md') (Join-Path $stage 'THIRD_PARTY_NOTICES.md')

    if ($StageOnly) {
        if ($isRelease -and $symbols) {
            Copy-Item (Join-Path $appBin $(if ($thin) { 'opencode_desktop_app.pdb' } else { 'opencode_desktop.pdb' })) $Out
        }
        $stagedFiles = @(if ($thin) { $exe, (Join-Path $stage 'opencode-desktop.dll') } else { $exe })
        foreach ($file in $stagedFiles) {
            $hash = (Get-FileHash -Algorithm SHA256 $file).Hash.ToLowerInvariant()
            '{0}  {1}  {2:N0} bytes' -f $hash, (Split-Path -Leaf $file), (Get-Item $file).Length
        }
        Write-Host "staged: $stage"
        return
    }

    $zip = Join-Path $Out "$stem.zip"
    Remove-Item -Force $zip -ErrorAction SilentlyContinue
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip
    $tarZst = Join-Path $Out "$stem.tar.zst"
    Remove-Item -Force $tarZst -ErrorAction SilentlyContinue
    $entries = @(Get-ChildItem -LiteralPath $stage | Sort-Object Name | ForEach-Object Name)
    $zstLevel = if ($channel -eq 'stable') { 19 } else { 3 }
    & "$env:SystemRoot\System32\tar.exe" --format paxr --zstd --options "zstd:compression-level=$zstLevel,zstd:threads=0" -cf $tarZst -C $stage -- @entries
    if ($LASTEXITCODE -ne 0) { throw "creating $tarZst failed" }
    $embed = $tarZst
    Remove-Item -Recurse -Force $stage
    # The PDB keeps the name its image looks for beside itself: the library's, which holds the app.
    if ($isRelease -and $symbols) { Copy-Item (Join-Path $appBin $(if ($thin) { 'opencode_desktop_app.pdb' } else { 'opencode_desktop.pdb' })) $Out }
}

$env:OPENCODE_RUNE_SETUP_PAYLOAD = $embed
try {
    Invoke-Cargo (@('build', '-p', 'opencode-rune-setup') + $flags)
} finally {
    Remove-Item Env:OPENCODE_RUNE_SETUP_PAYLOAD
}
$setup = Join-Path $Out "$stem-setup.exe"
Copy-Item (Join-Path $bin 'opencode-rune-setup.exe') $setup -Force

foreach ($file in @(if (-not $Payload) { $zip, $tarZst }) + $setup) {
    $hash = (Get-FileHash -Algorithm SHA256 $file).Hash.ToLowerInvariant()
    '{0}  {1}  {2:N0} bytes' -f $hash, (Split-Path -Leaf $file), (Get-Item $file).Length
}
