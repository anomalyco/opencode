<#
.SYNOPSIS
  Builds OpenCode (Rune) for the browser (apps/web) and serves it on a local port.

.DESCRIPTION
  Builds apps/web for wasm32-unknown-unknown, runs wasm-bindgen, and puts the page in
  target/web/. Then serves that folder on http://127.0.0.1:<Port>; open it in Chrome or Edge
  (WebGPU) and give it a server URL, or open it with ?server=<url> (and &password=<pw>).

  The OpenCode server must allow the page's origin: a page on http://localhost:<any> or
  http://127.0.0.1:<any> always is. A page anywhere else needs `opencode serve --cors <origin>`.

  Needs: rustup's wasm32-unknown-unknown target, wasm-bindgen-cli at the Cargo.lock version
  (cargo install wasm-bindgen-cli --version <v> --locked), Bun or Node.js 18+ for the build's steps
  (scripts/web-*.mjs; a CI runner has Node), optional Binaryen wasm-opt (on PATH, WASM_OPT, or
  auto-downloaded into ~/.cache/binaryen on Linux x86_64) for the release -Oz size pass, and Bun
  for -Check and for the server.

.EXAMPLE
  pwsh scripts/web.ps1                      # release build, serve on 8790
  pwsh scripts/web.ps1 -Playground          # opt-in zero-backend WebGPU playground (target/web-playground on 8791)
  pwsh scripts/web.ps1 -Playground -Check   # cargo check the playground feature for wasm32 + web-clock
  pwsh scripts/web.ps1 -Dev -Port 8791      # quicker build, bigger and slower page
  pwsh scripts/web.ps1 -NoServe             # build only (CI)
  pwsh scripts/web.ps1 -NoBuild             # serve the last build
  pwsh scripts/web.ps1 -SkipCargo           # package what cargo last built (a build run elsewhere)
  pwsh scripts/web.ps1 -SkipCargo -Names -Out <dir>   # the same, keeping function names for a profile
  pwsh scripts/web.ps1 -Check               # cargo check the app for the web, and that it names no std clock (before a push)
  pwsh scripts/web.ps1 -Check -Cargo <wrapper.ps1>   # the same through a cargo wrapper script
#>
param(
  [int]$Port = 8790,
  [switch]$Playground,
  [switch]$Dev,
  [switch]$FastRelease,
  [switch]$NoBuild,
  [switch]$SkipCargo,
  [switch]$NoServe,
  [switch]$Check,
  # Keep the module's function names (a release build drops them), for a CPU profile that names them.
  [switch]$Names,
  [string]$Cargo = $env:CARGO,
  [string]$Out
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if ($Playground -and -not $PSBoundParameters.ContainsKey('Port')) { $Port = 8791 }
if (-not $Out) { $Out = Join-Path $root ($(if ($Playground) { 'target/web-playground' } else { 'target/web' })) }
$fastRelease = [bool]$FastRelease -or $env:OPENCODE_WEB_FAST -eq '1'
$splitEnabled = -not $Dev
$buildProfile = if ($Dev) { 'debug' } else { 'release' }

if (-not $NoBuild) {
  # A wrapper script runs through pwsh; anything else is cargo itself.
  $runCargo = if (-not $Cargo) { 'cargo' } elseif ($Cargo -like '*.ps1') { 'pwsh' } else { $Cargo }
  $wrap = if ($Cargo -like '*.ps1') { @('-NoProfile', '-File', $Cargo) } else { @() }

  # Shared wasm32 rustflags builder used by both -Check and the main build: always seeds
  # .cargo/config.toml's required wasm32 flags first, then appends any caller flags (preserving
  # caller precedence), the 2 MiB shadow stack (if absent), and --remap-path-prefix entries so
  # core::panic::Location paths do not bloat .rodata in app_bg.wasm.
  $script:opencodeDesktopOutDir = $null
  function Invoke-WebCargo {
    param([string[]]$CargoArgs, [switch]$CaptureDesktopOutDir, [switch]$SplitWasm)
    $sep = [char]0x1f
    $flags = [System.Collections.Generic.List[string]]::new()
    $flags.Add('--cfg')
    $flags.Add('getrandom_backend="wasm_js"')
    # Omit -C target-feature=+simd128: WebKit JSC's ARM64 OMG JIT can drop bits 64-127 of a v128
    # constant in q8-q15 across a call when inlining a SIMD callee into a non-SIMD caller
    # (WebKit#72164 / CVE-2026-64780, WebKit#82140 / bugs.webkit.org/332325; see #74760).
    if ($SplitWasm) {
      $flags.Add('--cfg')
      $flags.Add('rune_wasm_split')
      if ($CargoArgs.Length -eq 0 -or $CargoArgs[0] -ne 'check') {
        $flags.Add('-C')
        $flags.Add('link-arg=--emit-relocs')
        $flags.Add('-C')
        $flags.Add('link-arg=--no-merge-data-segments')
      }
    }
    if (-not [string]::IsNullOrEmpty($env:CARGO_ENCODED_RUSTFLAGS)) {
      foreach ($flag in ($env:CARGO_ENCODED_RUSTFLAGS -split [string]$sep)) {
        if ($flag.Length -gt 0) { $flags.Add($flag) }
      }
    } else {
      foreach ($raw in @($env:CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS, $env:RUSTFLAGS)) {
        if (-not [string]::IsNullOrWhiteSpace($raw)) {
          foreach ($tok in ($raw -split '\s+')) {
            if ($tok.Length -gt 0) { $flags.Add($tok) }
          }
        }
      }
    }
    # 2 MiB linear-memory shadow stack (default 1 MiB traps at 167 nested Markdown bullet levels;
    # 2 MiB fits the 255-level nesting bound with +16 Wasm pages and +0 wire bytes).
    if (-not ($flags | Where-Object { $_ -match '-zstack-size=' })) {
      $flags.Add('-C')
      $flags.Add('link-arg=-zstack-size=2097152')
    }
    $rootNorm = $root.TrimEnd('\', '/')
    $flags.Add("--remap-path-prefix=$rootNorm=/app")
    $cargoHome = if (-not [string]::IsNullOrWhiteSpace($env:CARGO_HOME)) {
      $env:CARGO_HOME
    } else {
      $homeDir = if ($HOME) { $HOME } else { $env:USERPROFILE }
      if (-not [string]::IsNullOrWhiteSpace($homeDir)) { Join-Path $homeDir '.cargo' } else { $null }
    }
    if (-not [string]::IsNullOrWhiteSpace($cargoHome)) {
      $cargoHomeNorm = $cargoHome.TrimEnd('\', '/')
      $cargoReg = Join-Path (Join-Path $cargoHomeNorm 'registry') 'src'
      $cargoGit = Join-Path (Join-Path $cargoHomeNorm 'git') 'checkouts'
      $flags.Add("--remap-path-prefix=$cargoReg=/cargo/reg")
      $flags.Add("--remap-path-prefix=$cargoGit=/cargo/git")
    }
    $rustcSysroot = ((& rustc --print sysroot) | Out-String).Trim().TrimEnd('\', '/')
    if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrWhiteSpace($rustcSysroot)) {
      $flags.Add("--remap-path-prefix=$rustcSysroot=/rustc")
    }
    $prevEncodedRustflags = $env:CARGO_ENCODED_RUSTFLAGS
    $prevRustflags = $env:RUSTFLAGS
    $prevWasmRustflags = $env:CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS
    $prevRuneVersion = $env:OPENCODE_RUNE_VERSION
    $prevRuneChannel = $env:OPENCODE_RUNE_BUILD_CHANNEL
    try {
      $env:RUSTFLAGS = $null
      $env:CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS = $null
      $env:CARGO_ENCODED_RUSTFLAGS = ($flags.ToArray()) -join $sep
      # Forward release-workflow OPENCODE_VERSION / OPENCODE_CHANNEL (from .github/workflows/release.yml)
      # into OPENCODE_RUNE_* across the wasm32 workspace unless already overridden by the caller,
      # matching desktop build jobs' channel mapping (`latest` -> `stable`, `pr`/other -> `dev`).
      if ([string]::IsNullOrWhiteSpace($env:OPENCODE_RUNE_VERSION) -and -not [string]::IsNullOrWhiteSpace($env:OPENCODE_VERSION)) {
        $env:OPENCODE_RUNE_VERSION = $env:OPENCODE_VERSION.Trim()
      }
      if ([string]::IsNullOrWhiteSpace($env:OPENCODE_RUNE_BUILD_CHANNEL) -and -not [string]::IsNullOrWhiteSpace($env:OPENCODE_CHANNEL)) {
        $env:OPENCODE_RUNE_BUILD_CHANNEL = switch ($env:OPENCODE_CHANNEL.Trim().ToLowerInvariant()) {
          'latest' { 'stable' }
          'stable' { 'stable' }
          'beta' { 'beta' }
          'local' { 'local' }
          default { 'dev' }
        }
      }
      if ($CaptureDesktopOutDir) {
        $script:opencodeDesktopOutDir = $null
        $matchedWasmOutDir = $false
        & $runCargo @wrap @CargoArgs --message-format=json-render-diagnostics | ForEach-Object {
          $line = [string]$_
          if ($line.StartsWith('{') -and $line.Contains('"build-script-executed"') -and $line.Contains('opencode-desktop')) {
            try {
              $msg = $line | ConvertFrom-Json
              if ($msg.reason -eq 'build-script-executed' -and $msg.out_dir -and $msg.package_id) {
                $pkgId = [string]$msg.package_id
                $outDir = [string]$msg.out_dir
                # Match exact package_id across Cargo pkgid specs (and legacy format) without
                # depending on the pre-1.100 build/<pkg>-<hash>/out directory layout.
                $isDesktop = $pkgId -match '(?:^opencode-desktop |#opencode-desktop(?:@|$)|/opencode-desktop#[0-9])'
                if ($isDesktop) {
                  $isWasmOut = ($outDir -match '[/\\]wasm32-unknown-unknown[/\\]') -or (Test-Path -LiteralPath (Join-Path (Join-Path $outDir 'web-plugins') 'index.json') -PathType Leaf)
                  if ($isWasmOut -or -not $matchedWasmOutDir) {
                    $script:opencodeDesktopOutDir = $outDir
                    if ($isWasmOut) { $matchedWasmOutDir = $true }
                  }
                }
              }
            } catch {}
          }
        }
        $script:webCargoExit = $LASTEXITCODE
      } else {
        & $runCargo @wrap @CargoArgs
        $script:webCargoExit = $LASTEXITCODE
      }
    } finally {
      $env:CARGO_ENCODED_RUSTFLAGS = $prevEncodedRustflags
      $env:RUSTFLAGS = $prevRustflags
      $env:CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS = $prevWasmRustflags
      $env:OPENCODE_RUNE_VERSION = $prevRuneVersion
      $env:OPENCODE_RUNE_BUILD_CHANNEL = $prevRuneChannel
    }
  }

  if ($Check) {
    $origCargoBuildJobs = $env:CARGO_BUILD_JOBS
    Push-Location $root
    try {
      if ($null -ne $env:CARGO_BUILD_JOBS -and [string]::IsNullOrWhiteSpace($env:CARGO_BUILD_JOBS)) {
        Remove-Item Env:CARGO_BUILD_JOBS -ErrorAction SilentlyContinue
      }
      $checkArgs = @('check', '-p', 'opencode-web', '--lib', '--target', 'wasm32-unknown-unknown')
      if ($Playground) { $checkArgs += @('--features', 'playground') }
      Invoke-WebCargo -CargoArgs $checkArgs -SplitWasm
      if ($script:webCargoExit) { exit $script:webCargoExit }
      # std::time::Instant panics in a browser; clippy can't ban it natively, where rune's is std's.
      & bun (Join-Path $PSScriptRoot 'web-clock.ts')
      exit $LASTEXITCODE
    } finally {
      if ($null -ne $origCargoBuildJobs) {
        $env:CARGO_BUILD_JOBS = $origCargoBuildJobs
      } else {
        Remove-Item Env:CARGO_BUILD_JOBS -ErrorAction SilentlyContinue
      }
      Pop-Location
    }
  }
  # The build's own steps (warming table, catalogs, Brotli, page) are plain JavaScript that Bun and
  # Node both run: a CI runner has Node and no Bun. With neither, stop here, before the long build,
  # rather than ship a page without its steps.
  $js = (Get-Command bun -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
  if (-not $js) {
    $js = (Get-Command node -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    if ($js -and [int]((& $js --version) -replace '^v(\d+).*', '$1') -lt 18) { throw "scripts/web.ps1 needs Bun or Node.js 18 or newer for its build steps; this Node is $(& $js --version)." }
  }
  if (-not $js) { throw 'scripts/web.ps1 needs Bun or Node.js 18 or newer on PATH for its build steps (scripts/web-*.mjs); neither is there.' }
  Write-Host "Build steps run with $js"
  $cargoArgs = @('build', '-p', 'opencode-web', '--lib', '--target', 'wasm32-unknown-unknown')
  if ($Playground) { $cargoArgs += @('--features', 'playground') }
  if (-not $Dev) {
    # Smallest Wasm bundle: opt-level = "z" + fat LTO + single codegen unit, while keeping hot
    # CPU-first Frame-0 rasterization crates (`zeno`, `rune-paint`, `rune-cpu-boot`) at
    # opt-level = 3 via Cargo `--config` (leaving root Cargo.toml untouched for native desktop).
    # Callers may still set CARGO_PROFILE_RELEASE_* env vars to override defaults for faster local
    # iteration.
    $cargoArgs += @(
      '--release',
      '--config', 'profile.release.package.zeno.opt-level=3',
      '--config', 'profile.release.package.rune-paint.opt-level=3',
      '--config', 'profile.release.package.rune-cpu-boot.opt-level=3'
    )
    if (-not $env:CARGO_PROFILE_RELEASE_OPT_LEVEL) { $cargoArgs += @('--config', 'profile.release.opt-level="z"') }
    if (-not $env:CARGO_PROFILE_RELEASE_LTO) { $cargoArgs += @('--config', $(if ($fastRelease) { 'profile.release.lto="thin"' } else { 'profile.release.lto="fat"' })) }
    if (-not $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS) { $cargoArgs += @('--config', $(if ($fastRelease) { 'profile.release.codegen-units=16' } else { 'profile.release.codegen-units=1' })) }
    if (-not $env:CARGO_PROFILE_RELEASE_DEBUG) { $cargoArgs += @('--config', 'profile.release.debug=0') }
    if (-not $env:CARGO_PROFILE_RELEASE_STRIP) { $cargoArgs += @('--config', 'profile.release.strip="debuginfo"') }
    if (-not $env:CARGO_PROFILE_RELEASE_INCREMENTAL) { $cargoArgs += @('--config', 'profile.release.incremental=false') }
  } else {
    if (-not $env:CARGO_PROFILE_DEV_DEBUG) { $cargoArgs += @('--config', 'profile.dev.debug=0') }
  }
  # Controls final `.br` precompression and Brotli-11 budget reporting (`rune split` always skips
  # duplicate Brotli-11 sizing via `RUNE_SPLIT_SKIP_BROTLI=1`).
  $emitBrotli = -not $Dev -and -not $fastRelease

  function Get-RuneRevShort {
    param($Package, [string]$PackageRoot)
    $revShort = if ($Package.source -and $Package.source -match '#([0-9a-fA-F]{7,40})$') {
      $Matches[1].Substring(0, [Math]::Min(12, $Matches[1].Length)).ToLowerInvariant()
    } elseif ($Package.source -and $Package.source -match 'rev=([0-9a-fA-F]{7,40})') {
      $Matches[1].Substring(0, [Math]::Min(12, $Matches[1].Length)).ToLowerInvariant()
    } else {
      ((Split-Path $PackageRoot -Leaf) -replace '[^A-Za-z0-9._-]', '_')
    }
    if ([string]::IsNullOrWhiteSpace($revShort)) { return 'local' }
    return $revShort
  }

  # Runs an independent companion Cargo build with an isolated per-process environment (clearing
  # host/wasm rustflags so companion builds never inherit or race on $env:* with opencode-web).
  # When -CaptureOutput is set, stdout/stderr are drained asynchronously immediately after Start()
  # so OS pipe buffers cannot fill and deadlock, and are printed only if the child exits non-zero.
  function Start-CompanionBuild {
    param(
      [Parameter(Mandatory)][string]$Name,
      [Parameter(Mandatory)][string]$FileName,
      [string[]]$PrefixArgs = @(),
      [Parameter(Mandatory)][string[]]$Arguments,
      [Parameter(Mandatory)][string]$WorkingDirectory,
      [string]$EncodedRustflags,
      [int]$Jobs = 0,
      [switch]$CaptureOutput
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $resolved = Get-Command $FileName -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    $psi.FileName = if ($resolved) { $resolved.Source } else { $FileName }
    $psi.WorkingDirectory = $WorkingDirectory
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = [bool]$CaptureOutput
    $psi.RedirectStandardOutput = [bool]$CaptureOutput
    $psi.RedirectStandardError = [bool]$CaptureOutput
    if ($CaptureOutput) {
      $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
      $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    }
    foreach ($arg in $PrefixArgs) { [void]$psi.ArgumentList.Add($arg) }
    foreach ($arg in $Arguments) { [void]$psi.ArgumentList.Add($arg) }
    [void]$psi.Environment.Remove('RUSTFLAGS')
    [void]$psi.Environment.Remove('CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS')
    $callerEncodedRustflags = $psi.Environment['CARGO_ENCODED_RUSTFLAGS']
    [void]$psi.Environment.Remove('CARGO_ENCODED_RUSTFLAGS')
    if (-not [string]::IsNullOrEmpty($EncodedRustflags)) {
      # Preserve a caller-provided --sysroot, which the companion's own encoded
      # rustflags would otherwise drop (e.g. Homebrew's split-sysroot layout, where
      # the wasm32 stdlib lives outside the default rustc sysroot).
      if (-not [string]::IsNullOrWhiteSpace($callerEncodedRustflags)) {
        $encodedSep = [string][char]0x1f
        $flags = $EncodedRustflags -split $encodedSep
        if (-not ($flags | Where-Object { $_ -eq '--sysroot' -or $_.StartsWith('--sysroot=') })) {
          $callerFlags = $callerEncodedRustflags -split $encodedSep
          for ($i = 0; $i -lt $callerFlags.Length; $i++) {
            if ($callerFlags[$i] -eq '--sysroot' -and $i + 1 -lt $callerFlags.Length) {
              $EncodedRustflags = (@($flags) + @('--sysroot', $callerFlags[$i + 1])) -join $encodedSep
              break
            }
            if ($callerFlags[$i].StartsWith('--sysroot=')) {
              $EncodedRustflags = (@($flags) + @($callerFlags[$i])) -join $encodedSep
              break
            }
          }
        }
      }
      $psi.Environment['CARGO_ENCODED_RUSTFLAGS'] = $EncodedRustflags
    }
    if ($Jobs -gt 0 -and (-not $psi.Environment.ContainsKey('CARGO_BUILD_JOBS') -or [string]::IsNullOrWhiteSpace($psi.Environment['CARGO_BUILD_JOBS']))) {
      $psi.Environment['CARGO_BUILD_JOBS'] = "$Jobs"
    }
    $proc = [System.Diagnostics.Process]::new()
    $proc.StartInfo = $psi
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
      if (-not $proc.Start()) {
        throw "Failed to start companion build ($Name): $($psi.FileName)"
      }
      $stdoutTask = if ($CaptureOutput) { $proc.StandardOutput.ReadToEndAsync() } else { $null }
      $stderrTask = if ($CaptureOutput) { $proc.StandardError.ReadToEndAsync() } else { $null }
    } catch {
      try { if (-not $proc.HasExited) { $proc.Kill($true) } } catch {}
      try { $proc.Dispose() } catch {}
      throw
    }
    [pscustomobject]@{
      Name       = $Name
      Process    = $proc
      StdoutTask = $stdoutTask
      StderrTask = $stderrTask
      Stopwatch  = $sw
      Captured   = [bool]$CaptureOutput
      Completed  = $false
    }
  }

  function Stop-CompanionBuild {
    param($Job)
    if ($null -eq $Job -or $Job.Completed) { return }
    $Job.Completed = $true
    $proc = $Job.Process
    if ($null -eq $proc) { return }
    try {
      if (-not $proc.HasExited) {
        $proc.Kill($true)
        [void]$proc.WaitForExit(5000)
      }
    } catch {}
    try { if ($Job.StdoutTask -and $Job.StdoutTask.IsFaulted) { [void]$Job.StdoutTask.Exception } } catch {}
    try { if ($Job.StderrTask -and $Job.StderrTask.IsFaulted) { [void]$Job.StderrTask.Exception } } catch {}
    try { $proc.Dispose() } catch {}
    $Job.Process = $null
  }

  function Wait-CompanionBuild {
    param([Parameter(Mandatory)]$Job)
    if ($Job.Completed) { return }
    $proc = $Job.Process
    $stdout = ''
    $stderr = ''
    $exitCode = -1
    try {
      while (-not $proc.WaitForExit(250)) {}
      $proc.WaitForExit()
      if ($Job.StdoutTask) { $stdout = $Job.StdoutTask.GetAwaiter().GetResult() }
      if ($Job.StderrTask) { $stderr = $Job.StderrTask.GetAwaiter().GetResult() }
      $exitCode = $proc.ExitCode
      $Job.Stopwatch.Stop()
    } finally {
      Stop-CompanionBuild $Job
    }
    if ($exitCode -ne 0) {
      if (-not [string]::IsNullOrEmpty($stdout)) { [Console]::Out.Write($stdout); if (-not $stdout.EndsWith("`n")) { [Console]::Out.WriteLine() } }
      if (-not [string]::IsNullOrEmpty($stderr)) { [Console]::Error.Write($stderr); if (-not $stderr.EndsWith("`n")) { [Console]::Error.WriteLine() } }
      throw "cargo build ($($Job.Name)) failed ($exitCode)"
    }
    if ($Job.Captured) {
      $elapsed = [string]::Format([System.Globalization.CultureInfo]::InvariantCulture, '{0:0.0}s', $Job.Stopwatch.Elapsed.TotalSeconds)
      Write-Host "companion build ($($Job.Name)) finished in $elapsed"
    }
  }

  $origCargoBuildJobs = $env:CARGO_BUILD_JOBS
  $companionJobs = @{}
  $startedCompanions = [System.Collections.Generic.List[object]]::new()
  try {
    if ($null -ne $env:CARGO_BUILD_JOBS -and [string]::IsNullOrWhiteSpace($env:CARGO_BUILD_JOBS)) {
      Remove-Item Env:CARGO_BUILD_JOBS -ErrorAction SilentlyContinue
    }
    # Populate the pinned Rune git checkout once up front so independent companion builds
    # (rune-cli, mermaid-wasm, spell-wasm, terminal-wasm) know their manifests and disjoint
    # --target-dir paths before opencode-web starts.
    $callerCwd = (Get-Location).ProviderPath
    Push-Location $root
    try {
      $meta = & $runCargo @wrap metadata --locked --format-version 1 --filter-platform wasm32-unknown-unknown --manifest-path (Join-Path $root 'Cargo.toml') | ConvertFrom-Json
      if ($LASTEXITCODE) { throw "cargo metadata failed ($LASTEXITCODE)" }
    } finally { Pop-Location }
    $runeKitPkg = $meta.packages | Where-Object { $_.name -eq 'rune-kit-core' } | Select-Object -First 1
    if (-not $runeKitPkg) { throw 'cargo metadata did not resolve rune-kit-core for asset staging.' }
    $runeKitDir = Split-Path $runeKitPkg.manifest_path -Parent
    $runeMermaidPkg = $meta.packages | Where-Object { $_.name -eq 'rune-mermaid' } | Select-Object -First 1
    if (-not $runeMermaidPkg) { throw 'cargo metadata did not resolve rune-mermaid for mermaid.wasm staging.' }
    $runeMermaidDir = Split-Path $runeMermaidPkg.manifest_path -Parent
    $runeSpellPkg = $meta.packages | Where-Object { $_.name -eq 'rune-spell' } | Select-Object -First 1
    if (-not $runeSpellPkg) { throw 'cargo metadata did not resolve rune-spell for spell.wasm staging.' }
    $runeSpellDir = Split-Path $runeSpellPkg.manifest_path -Parent

    $companionSpecs = [ordered]@{}
    if (-not $SkipCargo) {
      $flagSep = [char]0x1f
      $companionFastArgs = @()
      if ($fastRelease) {
        # Mirror `opencode-web`'s fast-release LTO/CGU overrides on Wasm companions while leaving
        # their `opt-level`, full-release (`$fastRelease -eq $false`) defaults, and caller
        # `CARGO_PROFILE_RELEASE_*` env overrides untouched.
        if (-not $env:CARGO_PROFILE_RELEASE_LTO) { $companionFastArgs += @('--config', 'profile.release.lto="thin"') }
        if (-not $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS) { $companionFastArgs += @('--config', 'profile.release.codegen-units=16') }
      }
      if ($splitEnabled -and [string]::IsNullOrWhiteSpace($env:RUNE_CLI)) {
        $cliRuneRoot = Split-Path (Split-Path $runeKitDir -Parent) -Parent
        $cliRevShort = Get-RuneRevShort $runeKitPkg $cliRuneRoot
        $cliTarget = Join-Path $meta.target_directory "rune-cli/$cliRevShort"
        # `rune-cli` is a host-only build tool (never shipped; emitted `.wasm` outputs are unchanged).
        # Always disable LTO, widen CGUs, and keep `opt-level=2` (never `opt-level=1` due to a
        # rustc 1.99.1 AArch64 miscompile) without appending `$companionFastArgs` to avoid duplicate
        # `--config` flags.
        $cliProfileArgs = @()
        if (-not $env:CARGO_PROFILE_RELEASE_OPT_LEVEL) { $cliProfileArgs += @('--config', 'profile.release.opt-level=2') }
        if (-not $env:CARGO_PROFILE_RELEASE_LTO) { $cliProfileArgs += @('--config', 'profile.release.lto=false') }
        if (-not $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS) { $cliProfileArgs += @('--config', 'profile.release.codegen-units=16') }
        $companionSpecs['rune-cli'] = @{
          Name             = 'rune-cli'
          Arguments        = @('build', '--locked', '--release', '-p', 'rune-cli', '--target-dir', $cliTarget) + $cliProfileArgs
          WorkingDirectory = $cliRuneRoot
          EncodedRustflags = $null
        }
      }
      if ([string]::IsNullOrWhiteSpace($env:MERMAID_WASM) -and -not (Test-Path -LiteralPath (Join-Path $runeMermaidDir 'assets/mermaid.wasm') -PathType Leaf)) {
        $mermaidRuneRoot = Split-Path (Split-Path $runeMermaidDir -Parent) -Parent
        $mermaidManifest = Join-Path $mermaidRuneRoot 'tools/mermaid-wasm/Cargo.toml'
        if (-not (Test-Path -LiteralPath $mermaidManifest -PathType Leaf)) { throw "Missing rune-mermaid guest crate: $mermaidManifest (or set MERMAID_WASM)" }
        $mermaidRevShort = Get-RuneRevShort $runeMermaidPkg $mermaidRuneRoot
        $mermaidTarget = Join-Path $meta.target_directory "mermaid-wasm/$mermaidRevShort"
        $companionSpecs['mermaid-wasm'] = @{
          Name             = 'mermaid-wasm'
          Arguments        = @('build', '--locked', '--release', '--target', 'wasm32-unknown-unknown', '--manifest-path', $mermaidManifest, '--target-dir', $mermaidTarget) + $companionFastArgs
          WorkingDirectory = $callerCwd
          EncodedRustflags = @("--remap-path-prefix=$mermaidRuneRoot=/rune", '-C', 'link-arg=--max-memory=67108864') -join $flagSep
        }
      }
      if ([string]::IsNullOrWhiteSpace($env:SPELL_WASM) -and -not (Test-Path -LiteralPath (Join-Path $runeSpellDir 'assets/spell.wasm') -PathType Leaf)) {
        $spellRuneRoot = Split-Path (Split-Path $runeSpellDir -Parent) -Parent
        $spellManifest = Join-Path $spellRuneRoot 'tools/spell-wasm/Cargo.toml'
        if (-not (Test-Path -LiteralPath $spellManifest -PathType Leaf)) { throw "Missing rune-spell guest crate: $spellManifest (or set SPELL_WASM)" }
        $spellRevShort = Get-RuneRevShort $runeSpellPkg $spellRuneRoot
        $spellTarget = Join-Path $meta.target_directory "spell-wasm/$spellRevShort"
        $companionSpecs['spell-wasm'] = @{
          Name             = 'spell-wasm'
          Arguments        = @('build', '--locked', '--release', '--target', 'wasm32-unknown-unknown', '--manifest-path', $spellManifest, '--target-dir', $spellTarget) + $companionFastArgs
          WorkingDirectory = $callerCwd
          EncodedRustflags = @("--remap-path-prefix=$spellRuneRoot=/rune", '-C', 'link-arg=--max-memory=268435456') -join $flagSep
        }
      }
      if ([string]::IsNullOrWhiteSpace($env:TERMINAL_WASM)) {
        $terminalManifest = Join-Path $root 'tools/terminal-wasm/Cargo.toml'
        if (-not (Test-Path -LiteralPath $terminalManifest -PathType Leaf)) { throw "Missing terminal-wasm guest crate: $terminalManifest (or set TERMINAL_WASM)" }
        $terminalTarget = Join-Path $meta.target_directory 'terminal-wasm'
        $rootNorm = $root.TrimEnd('\', '/')
        $companionSpecs['terminal-wasm'] = @{
          Name             = 'terminal-wasm'
          Arguments        = @('build', '--locked', '--release', '--target', 'wasm32-unknown-unknown', '--manifest-path', $terminalManifest, '--target-dir', $terminalTarget) + $companionFastArgs
          WorkingDirectory = $callerCwd
          EncodedRustflags = @("--remap-path-prefix=$rootNorm=/app", '-C', 'link-arg=--max-memory=268435456') -join $flagSep
        }
      }
    }

    $parallelCompanions = (-not $SkipCargo) -and ($env:OPENCODE_WEB_SERIAL_COMPANIONS -ne '1') -and ([Environment]::ProcessorCount -ge 8)
    function Complete-CompanionBuild {
      param([Parameter(Mandatory)][string]$Name)
      if ($companionJobs.ContainsKey($Name)) {
        Wait-CompanionBuild $companionJobs[$Name]
        return
      }
      $spec = $companionSpecs[$Name]
      if ($null -eq $spec) { throw "Missing companion build spec for '$Name'." }
      $job = Start-CompanionBuild @spec -FileName $runCargo -PrefixArgs $wrap
      [void]$startedCompanions.Add($job)
      Wait-CompanionBuild $job
    }

    $hasCallerCargoJobs = -not [string]::IsNullOrWhiteSpace($env:CARGO_BUILD_JOBS)
    if ($parallelCompanions -and $companionSpecs.Count -gt 0) {
      $companionJobsLimit = 0
      if ($hasCallerCargoJobs) {
        Write-Host ("Starting parallel companion builds (CARGO_BUILD_JOBS={0}): {1}" -f $env:CARGO_BUILD_JOBS, (@($companionSpecs.Keys) -join ', '))
      } else {
        # Cap total concurrent companion `CARGO_BUILD_JOBS` to half of `ProcessorCount` while
        # leaving `opencode-web` uncapped so all cores stay available for its critical-path tail
        # once companions finish (Cargo cannot raise `-j` mid-build).
        $totalCores = [Math]::Max(1, [Environment]::ProcessorCount)
        $activeCompanions = $companionSpecs.Count
        $companionJobsLimit = [Math]::Max(1, [int][Math]::Floor([Math]::Floor($totalCores / 2) / $activeCompanions))
        Write-Host ("Starting parallel companion builds ({0} jobs each; opencode-web uncapped; {1} cores): {2}" -f $companionJobsLimit, $totalCores, (@($companionSpecs.Keys) -join ', '))
      }
      foreach ($spec in $companionSpecs.Values) {
        $job = Start-CompanionBuild @spec -FileName $runCargo -PrefixArgs $wrap -Jobs $companionJobsLimit -CaptureOutput
        $companionJobs[$spec.Name] = $job
        [void]$startedCompanions.Add($job)
      }
    }
    if (-not $SkipCargo) {
      Push-Location $root
      try {
        Invoke-WebCargo -CargoArgs $cargoArgs -CaptureDesktopOutDir -SplitWasm:$splitEnabled
        if ($script:webCargoExit) { throw "cargo build failed ($script:webCargoExit)" }
      } finally { Pop-Location }
    }

    $wasm = Join-Path $meta.target_directory "wasm32-unknown-unknown/$buildProfile/opencode_web.wasm"
    $want = (Select-String (Join-Path $root 'Cargo.lock') -Pattern '^name = "wasm-bindgen"$' -Context 0, 1).Context.PostContext[0] -replace '.*"(.*)".*', '$1'
    $have = (& wasm-bindgen --version) -replace 'wasm-bindgen ', ''
    if ($have -ne $want) { throw "wasm-bindgen $have doesn't match Cargo.lock's ${want}: cargo install wasm-bindgen-cli --version $want --locked" }

    # Build into a staging folder, then swap it in, so a page loading mid-build never mixes builds.
    $next = "$Out.next"
    Remove-Item -Recurse -Force $next -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force $next | Out-Null
    $wasmOut = Join-Path $next 'app_bg.wasm'
    $wasmOpt = $null
    $wasmOptFeatures = @(
      '--enable-bulk-memory',
      '--enable-nontrapping-float-to-int',
      '--enable-sign-ext',
      '--enable-mutable-globals',
      '--enable-reference-types',
      '--enable-multivalue',
      '--enable-extended-const'
    )
    if (-not $Dev -and -not $fastRelease) {
      # Binaryen -Oz pass scoped to baseline Wasm features (no tail-call or exception-handling so
      # output runs on Chrome/Edge 114+, Firefox 112+, Safari/iOS 17.4+), keeping the `name` section
      # (-g) so `web-warm.mjs` can resolve warming function names and `__stack_pointer` before stripping.
      $wasmOpt = if (-not [string]::IsNullOrWhiteSpace($env:WASM_OPT)) {
        $cmd = Get-Command $env:WASM_OPT -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $cmd) { throw "WASM_OPT '$env:WASM_OPT' not found." }
        $cmd.Source
      } else {
        (Get-Command wasm-opt -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
      }
      if (-not $wasmOpt) {
        $binaryenVersion = 'version_134.a'
        $binaryenSha256 = '1d36402f83ccef82f7d53ed5cc4a1f55b73b4e9e141e469397cdcdc33d46f6dd'
        $binaryenDir = Join-Path $HOME ".cache/binaryen/$binaryenVersion"
        $cachedWasmOpt = Join-Path $binaryenDir $(if ($IsWindows) { 'bin/wasm-opt.exe' } else { 'bin/wasm-opt' })
        if (Test-Path -LiteralPath $cachedWasmOpt -PathType Leaf) {
          $wasmOpt = (Get-Command $cachedWasmOpt -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
        }
        if (-not $wasmOpt -and $IsLinux -and [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq [System.Runtime.InteropServices.Architecture]::X64) {
          $binaryenUrl = "https://github.com/WebAssembly/binaryen/releases/download/$binaryenVersion/binaryen-$binaryenVersion-x86_64-linux.tar.gz"
          $archive = Join-Path ([System.IO.Path]::GetTempPath()) "binaryen-$binaryenVersion-x86_64-linux.$PID.tar.gz"
          $binaryenStage = "$binaryenDir.tmp.$PID"
          $prevProgress = $ProgressPreference
          try {
            Write-Host "Downloading Binaryen $binaryenVersion (wasm-opt)..."
            $ProgressPreference = 'SilentlyContinue'
            Invoke-WebRequest -Uri $binaryenUrl -OutFile $archive -MaximumRetryCount 3 -RetryIntervalSec 2
            $actualSha = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actualSha -ne $binaryenSha256) {
              throw "Binaryen $binaryenVersion SHA-256 mismatch: expected $binaryenSha256, got $actualSha"
            }
            Remove-Item -Recurse -Force $binaryenStage -ErrorAction SilentlyContinue
            New-Item -ItemType Directory -Force $binaryenStage | Out-Null
            & tar -xzf $archive --strip-components=1 -C $binaryenStage
            if ($LASTEXITCODE) { throw "tar failed extracting Binaryen ($LASTEXITCODE)" }
            if (-not (Test-Path -LiteralPath (Join-Path $binaryenStage 'bin/wasm-opt') -PathType Leaf)) {
              throw "Binaryen $binaryenVersion archive did not contain bin/wasm-opt"
            }
            New-Item -ItemType Directory -Force (Split-Path $binaryenDir -Parent) | Out-Null
            Remove-Item -Recurse -Force $binaryenDir -ErrorAction SilentlyContinue
            Move-Item $binaryenStage $binaryenDir
            $wasmOpt = (Get-Command $cachedWasmOpt -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
            if (-not $wasmOpt) { throw "Extracted Binaryen wasm-opt at '$cachedWasmOpt' is not executable." }
          } finally {
            $ProgressPreference = $prevProgress
            Remove-Item -Force $archive -ErrorAction SilentlyContinue
            Remove-Item -Recurse -Force $binaryenStage -ErrorAction SilentlyContinue
          }
        }
      }
      if (-not $wasmOpt) {
        Write-Warning 'wasm-opt not found on PATH (install Binaryen or set WASM_OPT for the -Oz size pass); skipping wasm-opt.'
      }
    }

    # Runs independent `wasm-opt` jobs in one LPT-sorted (largest pre-opt input first) parallel
    # pool, capturing per-item output to temp files so parallel logs never interleave and emitting
    # results/failures in deterministic `(Order, Name)` order.
    function Invoke-WasmOptPool {
      param(
        [Parameter(Mandatory)][string]$WasmOptPath,
        [Parameter(Mandatory)][AllowEmptyCollection()][System.Collections.Generic.List[hashtable]]$Jobs
      )
      if ($Jobs.Count -eq 0) { return }
      $sized = foreach ($job in $Jobs) {
        $inPath = [string]$job.Input
        [pscustomobject]@{
          Name        = [string]$job.Name
          Input       = $inPath
          Output      = [string]$job.Output
          Args        = [string[]]@($job.Args)
          Order       = [int]$job.Order
          ShowSavings = [bool]$job.ShowSavings
          Before      = [int64](Get-Item -LiteralPath $inPath).Length
        }
      }
      $scheduled = @(
        $sized | Sort-Object -Property @(
          @{ Expression = 'Before'; Descending = $true },
          @{ Expression = 'Order'; Ascending = $true },
          @{ Expression = 'Name'; Ascending = $true }
        )
      )
      $throttleLimit = [Math]::Min($scheduled.Count, [Math]::Max(1, [Environment]::ProcessorCount))
      $optResults = [System.Collections.Concurrent.ConcurrentBag[psobject]]::new()
      $scheduled | ForEach-Object -Parallel {
        $ErrorActionPreference = 'Stop'
        $PSNativeCommandUseErrorActionPreference = $false
        $item = $_
        $name = $item.Name
        $inPath = $item.Input
        $outPath = $item.Output
        $baseArgs = $item.Args
        $order = $item.Order
        $showSavings = $item.ShowSavings
        $beforeBytes = $item.Before
        $optTmp = "$outPath.opt"
        $stdoutPath = "$outPath.stdout"
        $stderrPath = "$outPath.stderr"
        $optExe = $using:WasmOptPath
        $results = $using:optResults
        $moved = $false
        $exitCode = 0
        try {
          $optArgs = @($baseArgs) + @('-o', $optTmp, $inPath)
          & $optExe @optArgs >$stdoutPath 2>$stderrPath
          $exitCode = $LASTEXITCODE
          $outText = Get-Content -Raw -LiteralPath $stdoutPath -ErrorAction SilentlyContinue
          $errText = Get-Content -Raw -LiteralPath $stderrPath -ErrorAction SilentlyContinue
          if ($exitCode) {
            $parts = @(@($outText, $errText) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) } | ForEach-Object { $_.Trim() })
            $detail = if ($parts.Count -eq 0) { '' } else { ": $($parts -join "`n")" }
            throw "wasm-opt ($name) failed ($exitCode)$detail"
          }
          $afterBytes = [int64](Get-Item -LiteralPath $optTmp).Length
          Move-Item -Force -LiteralPath $optTmp -Destination $outPath
          $moved = $true
          $results.Add([pscustomobject]@{
            Name        = $name
            Order       = $order
            ShowSavings = $showSavings
            ExitCode    = 0
            Before      = $beforeBytes
            After       = $afterBytes
            Stdout      = $outText
            Stderr      = $errText
            Error       = $null
          })
        } catch {
          $msg = if ([string]::IsNullOrEmpty($_.Exception.Message)) { "wasm-opt ($name) failed" } else { $_.Exception.Message }
          $results.Add([pscustomobject]@{
            Name        = $name
            Order       = $order
            ShowSavings = $showSavings
            ExitCode    = if ($exitCode -ne 0) { [int]$exitCode } else { 1 }
            Before      = $beforeBytes
            After       = 0L
            Stdout      = $null
            Stderr      = $null
            Error       = $msg
          })
        } finally {
          if (-not $moved) {
            Remove-Item -Force -LiteralPath $optTmp -ErrorAction SilentlyContinue
          }
          Remove-Item -Force -LiteralPath $stdoutPath -ErrorAction SilentlyContinue
          Remove-Item -Force -LiteralPath $stderrPath -ErrorAction SilentlyContinue
        }
      } -ThrottleLimit $throttleLimit
      $ordered = @(
        $optResults | Sort-Object -Property @(
          @{ Expression = 'Order'; Ascending = $true },
          @{ Expression = 'Name'; Ascending = $true }
        )
      )
      $failures = @($ordered | Where-Object { $null -ne $_.Error })
      if ($failures.Count -gt 0) {
        throw (($failures | ForEach-Object { $_.Error }) -join '; ')
      }
      if ($ordered.Count -ne $scheduled.Count) {
        throw ("wasm-opt optimized {0} of {1} modules" -f $ordered.Count, $scheduled.Count)
      }
      foreach ($res in $ordered) {
        if (-not [string]::IsNullOrWhiteSpace($res.Stdout)) { [Console]::Out.Write($res.Stdout); if (-not $res.Stdout.EndsWith("`n")) { [Console]::Out.WriteLine() } }
        if (-not [string]::IsNullOrWhiteSpace($res.Stderr)) { [Console]::Error.Write($res.Stderr); if (-not $res.Stderr.EndsWith("`n")) { [Console]::Error.WriteLine() } }
        if ($res.ShowSavings) {
          $savedBytes = $res.Before - $res.After
          $savedPct = if ($res.Before -gt 0) { 100.0 * $savedBytes / $res.Before } else { 0.0 }
          Write-Host ("wasm-opt -Oz --converge ({0}): {1:N0} -> {2:N0} bytes ({3:N0} bytes, {4:N2} MB / {5:N1}% saved)" -f $res.Name, $res.Before, $res.After, $savedBytes, ($savedBytes / 1MB), $savedPct)
        } else {
          Write-Host ("wasm-opt -Oz --converge ({0}): {1:N0} -> {2:N0} bytes" -f $res.Name, $res.Before, $res.After)
        }
      }
    }

    function Stage-CompanionWasm {
      param(
        [Parameter(Mandatory)][AllowEmptyCollection()][System.Collections.Generic.List[hashtable]]$OptJobs
      )
      # All three companion crates compile with `strip = true`, so omit `-g` even when `-Names` is set.
      $companionOptBaseArgs = [string[]](@('-Oz', '--converge') + $wasmOptFeatures)
      $mermaidOut = Join-Path $next 'mermaid.wasm'
      if (-not [string]::IsNullOrWhiteSpace($env:MERMAID_WASM)) {
        if (-not (Test-Path -LiteralPath $env:MERMAID_WASM -PathType Leaf)) { throw "MERMAID_WASM '$($env:MERMAID_WASM)' not found." }
        Copy-Item -LiteralPath $env:MERMAID_WASM -Destination $mermaidOut
      } elseif (Test-Path -LiteralPath (Join-Path $runeMermaidDir 'assets/mermaid.wasm') -PathType Leaf) {
        Copy-Item -LiteralPath (Join-Path $runeMermaidDir 'assets/mermaid.wasm') -Destination $mermaidOut
      } else {
        $mermaidRuneRoot = Split-Path (Split-Path $runeMermaidDir -Parent) -Parent
        $mermaidManifest = Join-Path $mermaidRuneRoot 'tools/mermaid-wasm/Cargo.toml'
        if (-not (Test-Path -LiteralPath $mermaidManifest -PathType Leaf)) { throw "Missing rune-mermaid guest crate: $mermaidManifest (or set MERMAID_WASM)" }
        $mermaidRevShort = Get-RuneRevShort $runeMermaidPkg $mermaidRuneRoot
        $mermaidTarget = Join-Path $meta.target_directory "mermaid-wasm/$mermaidRevShort"
        $mermaidBuilt = Join-Path $mermaidTarget 'wasm32-unknown-unknown/release/mermaid_wasm.wasm'
        if ($SkipCargo) {
          if (-not (Test-Path -LiteralPath $mermaidBuilt -PathType Leaf)) {
            throw "Missing prebuilt rune-mermaid module for -SkipCargo: $mermaidBuilt (rebuild without -SkipCargo or set MERMAID_WASM)"
          }
        } else {
          Complete-CompanionBuild 'mermaid-wasm'
        }
        if (-not (Test-Path -LiteralPath $mermaidBuilt -PathType Leaf)) { throw "Missing compiled rune-mermaid module: $mermaidBuilt" }
        if (-not $Dev -and -not $fastRelease -and $wasmOpt) {
          [void]$OptJobs.Add(@{ Name = 'mermaid.wasm'; Input = $mermaidBuilt; Output = $mermaidOut; Args = $companionOptBaseArgs; Order = 2; ShowSavings = $false })
        } else {
          Copy-Item -LiteralPath $mermaidBuilt -Destination $mermaidOut
        }
      }
      $spellOut = Join-Path $next 'spell.wasm'
      if (-not [string]::IsNullOrWhiteSpace($env:SPELL_WASM)) {
        if (-not (Test-Path -LiteralPath $env:SPELL_WASM -PathType Leaf)) { throw "SPELL_WASM '$($env:SPELL_WASM)' not found." }
        Copy-Item -LiteralPath $env:SPELL_WASM -Destination $spellOut
      } elseif (Test-Path -LiteralPath (Join-Path $runeSpellDir 'assets/spell.wasm') -PathType Leaf) {
        Copy-Item -LiteralPath (Join-Path $runeSpellDir 'assets/spell.wasm') -Destination $spellOut
      } else {
        $spellRuneRoot = Split-Path (Split-Path $runeSpellDir -Parent) -Parent
        $spellManifest = Join-Path $spellRuneRoot 'tools/spell-wasm/Cargo.toml'
        if (-not (Test-Path -LiteralPath $spellManifest -PathType Leaf)) { throw "Missing rune-spell guest crate: $spellManifest (or set SPELL_WASM)" }
        $spellRevShort = Get-RuneRevShort $runeSpellPkg $spellRuneRoot
        $spellTarget = Join-Path $meta.target_directory "spell-wasm/$spellRevShort"
        $spellBuilt = Join-Path $spellTarget 'wasm32-unknown-unknown/release/spell_wasm.wasm'
        if ($SkipCargo) {
          if (-not (Test-Path -LiteralPath $spellBuilt -PathType Leaf)) {
            throw "Missing prebuilt rune-spell module for -SkipCargo: $spellBuilt (rebuild without -SkipCargo or set SPELL_WASM)"
          }
        } else {
          Complete-CompanionBuild 'spell-wasm'
        }
        if (-not (Test-Path -LiteralPath $spellBuilt -PathType Leaf)) { throw "Missing compiled rune-spell module: $spellBuilt" }
        if (-not $Dev -and -not $fastRelease -and $wasmOpt) {
          [void]$OptJobs.Add(@{ Name = 'spell.wasm'; Input = $spellBuilt; Output = $spellOut; Args = $companionOptBaseArgs; Order = 2; ShowSavings = $false })
        } else {
          Copy-Item -LiteralPath $spellBuilt -Destination $spellOut
        }
      }
      $terminalOut = Join-Path $next 'terminal.wasm'
      if (-not [string]::IsNullOrWhiteSpace($env:TERMINAL_WASM)) {
        if (-not (Test-Path -LiteralPath $env:TERMINAL_WASM -PathType Leaf)) { throw "TERMINAL_WASM '$($env:TERMINAL_WASM)' not found." }
        Copy-Item -LiteralPath $env:TERMINAL_WASM -Destination $terminalOut
      } else {
        $terminalManifest = Join-Path $root 'tools/terminal-wasm/Cargo.toml'
        if (-not (Test-Path -LiteralPath $terminalManifest -PathType Leaf)) { throw "Missing terminal-wasm guest crate: $terminalManifest (or set TERMINAL_WASM)" }
        $terminalTarget = Join-Path $meta.target_directory 'terminal-wasm'
        $terminalBuilt = Join-Path $terminalTarget 'wasm32-unknown-unknown/release/terminal_wasm.wasm'
        if ($SkipCargo) {
          if (-not (Test-Path -LiteralPath $terminalBuilt -PathType Leaf)) {
            throw "Missing prebuilt terminal-wasm module for -SkipCargo: $terminalBuilt (rebuild without -SkipCargo or set TERMINAL_WASM)"
          }
        } else {
          Complete-CompanionBuild 'terminal-wasm'
        }
        if (-not (Test-Path -LiteralPath $terminalBuilt -PathType Leaf)) { throw "Missing compiled terminal-wasm module: $terminalBuilt" }
        if (-not $Dev -and -not $fastRelease -and $wasmOpt) {
          [void]$OptJobs.Add(@{ Name = 'terminal.wasm'; Input = $terminalBuilt; Output = $terminalOut; Args = $companionOptBaseArgs; Order = 2; ShowSavings = $false })
        } else {
          Copy-Item -LiteralPath $terminalBuilt -Destination $terminalOut
        }
      }
    }

    $companionsStaged = $false
    if ($splitEnabled) {
      $runeRoot = Split-Path (Split-Path $runeKitDir -Parent) -Parent
      $runeRevShort = Get-RuneRevShort $runeKitPkg $runeRoot

      if (-not [string]::IsNullOrWhiteSpace($env:RUNE_CLI)) {
        $cliCmd = Get-Command $env:RUNE_CLI -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($cliCmd) {
          $runeCliExe = $cliCmd.Source
        } elseif (Test-Path -LiteralPath $env:RUNE_CLI -PathType Leaf) {
          $runeCliExe = $env:RUNE_CLI
        } else {
          throw "RUNE_CLI '$env:RUNE_CLI' not found."
        }
      } else {
        $runeCliTarget = Join-Path $meta.target_directory "rune-cli/$runeRevShort"
        $runeCliBin = if ($IsWindows) { 'rune.exe' } else { 'rune' }
        $runeCliExe = Join-Path $runeCliTarget "release/$runeCliBin"
        if ($SkipCargo) {
          if (-not (Test-Path -LiteralPath $runeCliExe -PathType Leaf)) {
            throw "Missing prebuilt rune-cli for -SkipCargo: $runeCliExe (rebuild without -SkipCargo or set RUNE_CLI)"
          }
        } else {
          Complete-CompanionBuild 'rune-cli'
        }
        if (-not (Test-Path -LiteralPath $runeCliExe -PathType Leaf)) {
          throw "Missing compiled rune-cli binary: $runeCliExe"
        }
      }

      $splitChunkRe = '^[a-z0-9][a-z0-9_-]*(?:\.[a-z0-9][a-z0-9_-]*)?\.[0-9a-f]{12}\.wasm$'
      $splitMainRe = '^[a-z0-9][a-z0-9_-]*\.wasm$'
      $splitStage = Join-Path $next '.split'
      Remove-Item -Recurse -Force $splitStage -ErrorAction SilentlyContinue
      New-Item -ItemType Directory -Force $splitStage | Out-Null

      # 1. Split `opencode_web.wasm` into `main.wasm` + lazy chunks before `wasm-bindgen` and `wasm-opt`.
      & $runeCliExe split $wasm --out-dir $splitStage --pre-opt
      if ($LASTEXITCODE) { throw "rune split failed ($LASTEXITCODE)" }
      $stageManifestPath = Join-Path $splitStage 'split-manifest.json'
      if (-not (Test-Path -LiteralPath $stageManifestPath -PathType Leaf)) {
        throw "rune split finished without writing $stageManifestPath"
      }
      $preManifest = Get-Content -Raw -LiteralPath $stageManifestPath | ConvertFrom-Json
      $mainRel = [string]$preManifest.main.file
      if ([string]::IsNullOrWhiteSpace($mainRel) -or $mainRel -notmatch $splitMainRe) {
        throw "Unsafe main filename in split-manifest.json: '$mainRel'"
      }
      $mainStagePath = Join-Path $splitStage $mainRel
      if (-not (Test-Path -LiteralPath $mainStagePath -PathType Leaf)) {
        throw "rune split did not emit main wasm: $mainStagePath"
      }
      $chunkRels = [System.Collections.Generic.List[string]]::new()
      if ($null -ne $preManifest.shared -and -not [string]::IsNullOrWhiteSpace([string]$preManifest.shared.file)) {
        $chunkRels.Add([string]$preManifest.shared.file)
      }
      foreach ($ch in @($preManifest.chunks)) {
        if ($null -ne $ch -and -not [string]::IsNullOrWhiteSpace([string]$ch.file)) {
          $chunkRels.Add([string]$ch.file)
        }
      }
      foreach ($rel in $chunkRels) {
        if ($rel -notmatch $splitChunkRe) {
          throw "Unsafe split chunk filename in split-manifest.json: '$rel'"
        }
        $chunkPath = Join-Path $splitStage $rel
        if (-not (Test-Path -LiteralPath $chunkPath -PathType Leaf)) {
          throw "Missing split chunk emitted by rune split: $chunkPath"
        }
      }

      # 2. Run `wasm-bindgen` on `main.wasm` only so JS glue and snippets stay once in `app.js`.
      $bindgen = @('--target', 'web', '--keep-lld-exports', '--no-typescript', '--out-dir', $next, '--out-name', 'app')
      & wasm-bindgen @bindgen $mainStagePath
      if ($LASTEXITCODE) { throw "wasm-bindgen failed ($LASTEXITCODE)" }

      # 3. Optimize `app_bg.wasm` (keeping `-g` for `web-warm.mjs`), every split chunk, and any
      #    compiled companion modules in one LPT-sorted parallel `wasm-opt` pool so `app_bg.wasm`
      #    does not block the remaining cores and companions do not wait for a trailing barrier.
      if (-not $fastRelease -and $wasmOpt) {
        $wasmOptJobs = [System.Collections.Generic.List[hashtable]]::new()
        $mainBaseArgs = [string[]](@('-Oz', '-g', '--converge') + $wasmOptFeatures)
        [void]$wasmOptJobs.Add(@{
          Name        = 'main'
          Input       = $wasmOut
          Output      = $wasmOut
          Args        = $mainBaseArgs
          Order       = 0
          ShowSavings = $true
        })
        if ($chunkRels.Count -gt 0) {
          $chunkBaseArgs = [string[]](@('-Oz', '--converge') + $(if ($Names) { @('-g') } else { @() }) + $wasmOptFeatures)
          foreach ($rel in $chunkRels) {
            $chunkPath = Join-Path $splitStage $rel
            [void]$wasmOptJobs.Add(@{
              Name        = $rel
              Input       = $chunkPath
              Output      = $chunkPath
              Args        = $chunkBaseArgs
              Order       = 1
              ShowSavings = $false
            })
          }
        }
        Stage-CompanionWasm -OptJobs $wasmOptJobs
        $companionsStaged = $true
        Invoke-WasmOptPool -WasmOptPath $wasmOpt -Jobs $wasmOptJobs
      }

      # 4. Strip `name` and `producers` custom sections from unoptimized chunks when `-Names` is off
      #    so `--pre-opt` symbol names do not bloat fast-release chunks (preserving `rune_build_id`
      #    and `target_features`).
      if (-not $Names -and (-not $wasmOpt -or $fastRelease) -and $chunkRels.Count -gt 0) {
        $stripChunkScript = @'
const fs = require('node:fs');
const readU32 = (buf, at) => {
  let v = 0, shift = 0, p = at;
  for (;;) {
    if (p >= buf.length) throw new Error('truncated uleb128');
    const b = buf[p++];
    if (shift > 28 || (shift === 28 && (b & 0xf0) !== 0)) throw new Error('uleb128 overflow');
    v |= (b & 0x7f) << shift;
    if ((b & 0x80) === 0) return [v >>> 0, p];
    shift += 7;
  }
};
for (const file of process.argv.slice(1)) {
  const buf = fs.readFileSync(file);
  if (buf.length < 8 || buf[0] !== 0 || buf[1] !== 0x61 || buf[2] !== 0x73 || buf[3] !== 0x6d) {
    throw new Error('not a wasm module: ' + file);
  }
  const kept = [buf.subarray(0, 8)];
  let p = 8, stripped = false;
  while (p < buf.length) {
    const head = p;
    const id = buf[p++];
    const [size, bodyStart] = readU32(buf, p);
    const end = bodyStart + size;
    if (end > buf.length) throw new Error('truncated wasm section in ' + file);
    let drop = false;
    if (id === 0) {
      const [nlen, nstart] = readU32(buf, bodyStart);
      if (nstart + nlen > end) throw new Error('truncated custom section name in ' + file);
      const name = buf.subarray(nstart, nstart + nlen).toString('utf8');
      if (name === 'name' || name === 'producers') drop = true;
    }
    if (drop) stripped = true;
    else kept.push(buf.subarray(head, end));
    p = end;
  }
  if (stripped) fs.writeFileSync(file, Buffer.concat(kept));
}
'@
        $chunkPaths = @($chunkRels | ForEach-Object { Join-Path $splitStage $_ })
        & $js -e $stripChunkScript @chunkPaths
        if ($LASTEXITCODE) { throw "strip split chunk sections failed ($LASTEXITCODE)" }
      }

      # 5. Append warming table on `app_bg.wasm` before `--finalize-manifest` (reads `name` and
      #    `__stack_pointer`, then drops `name`/`producers` unless `--keep-names`).
      $warm = @($wasmOut, (Join-Path $root 'apps/web/warm.txt'))
      if ($Names) { $warm += '--keep-names' }
      & $js (Join-Path $PSScriptRoot 'web-warm.mjs') @warm
      if ($LASTEXITCODE) { throw "web-warm failed ($LASTEXITCODE)" }

      # 6. Finalize content hashes and stamp `rune_build_id` into `main.wasm`, then publish chunks,
      #    manifest (with `main.file = "app_bg.wasm"` and exact `raw_bytes`/`sha256`), and `chunk-loader.js`.
      Copy-Item -Force -LiteralPath $wasmOut -Destination $mainStagePath
      # Always skip `rune split`'s duplicate Brotli-11 sizing (no consumer reads `brotli_bytes`);
      # `web-brotli.mjs` below emits the authoritative `.br` files and budgets measure disk sizes.
      $hadSkipBrotli = Test-Path Env:RUNE_SPLIT_SKIP_BROTLI
      $prevSkipBrotli = $env:RUNE_SPLIT_SKIP_BROTLI
      try {
        $env:RUNE_SPLIT_SKIP_BROTLI = '1'
        & $runeCliExe split --finalize-manifest $splitStage
        if ($LASTEXITCODE) { throw "rune split --finalize-manifest failed ($LASTEXITCODE)" }
      } finally {
        if ($hadSkipBrotli -and $null -ne $prevSkipBrotli) {
          $env:RUNE_SPLIT_SKIP_BROTLI = $prevSkipBrotli
        } else {
          Remove-Item Env:RUNE_SPLIT_SKIP_BROTLI -ErrorAction SilentlyContinue
        }
      }
      Copy-Item -Force -LiteralPath $mainStagePath -Destination $wasmOut
      $finalManifest = Get-Content -Raw -LiteralPath $stageManifestPath | ConvertFrom-Json
      $finalChunkRels = [System.Collections.Generic.List[string]]::new()
      if ($null -ne $finalManifest.shared -and -not [string]::IsNullOrWhiteSpace([string]$finalManifest.shared.file)) {
        $finalChunkRels.Add([string]$finalManifest.shared.file)
      }
      foreach ($ch in @($finalManifest.chunks)) {
        if ($null -ne $ch -and -not [string]::IsNullOrWhiteSpace([string]$ch.file)) {
          $finalChunkRels.Add([string]$ch.file)
        }
      }
      foreach ($rel in $finalChunkRels) {
        if ($rel -notmatch $splitChunkRe) {
          throw "Unsafe finalized split chunk filename in split-manifest.json: '$rel'"
        }
        $srcChunk = Join-Path $splitStage $rel
        if (-not (Test-Path -LiteralPath $srcChunk -PathType Leaf)) {
          throw "Missing finalized split chunk: $srcChunk"
        }
        Copy-Item -Force -LiteralPath $srcChunk -Destination (Join-Path $next $rel)
      }
      $publishManifestScript = @'
const fs = require('node:fs'), path = require('node:path'), crypto = require('node:crypto');
const [srcManifest, nextDir] = process.argv.slice(1);
const manifest = JSON.parse(fs.readFileSync(srcManifest, 'utf8'));
const sha256 = (buf) => crypto.createHash('sha256').update(buf).digest('hex');
if (manifest.main && typeof manifest.main === 'object') {
  manifest.main.file = 'app_bg.wasm';
  const mainBytes = fs.readFileSync(path.join(nextDir, 'app_bg.wasm'));
  manifest.main.raw_bytes = mainBytes.length;
  manifest.main.sha256 = sha256(mainBytes);
}
const refresh = (entry) => {
  if (!entry || typeof entry !== 'object' || typeof entry.file !== 'string') return;
  const data = fs.readFileSync(path.join(nextDir, entry.file));
  entry.raw_bytes = data.length;
  entry.sha256 = sha256(data);
};
refresh(manifest.shared);
for (const chunk of manifest.chunks ?? []) refresh(chunk);
fs.writeFileSync(path.join(nextDir, 'split-manifest.json'), JSON.stringify(manifest, null, 2) + '\n', 'utf8');
'@
      & $js -e $publishManifestScript $stageManifestPath $next
      if ($LASTEXITCODE) { throw "publish split-manifest.json failed ($LASTEXITCODE)" }
      $chunkLoaderSrc = Join-Path $runeRoot 'scripts/web-chunk-loader.mjs'
      if (-not (Test-Path -LiteralPath $chunkLoaderSrc -PathType Leaf)) {
        throw "Missing Rune split chunk loader: $chunkLoaderSrc"
      }
      Copy-Item -Force -LiteralPath $chunkLoaderSrc -Destination (Join-Path $next 'chunk-loader.js')
      Remove-Item -Recurse -Force $splitStage -ErrorAction SilentlyContinue
    } else {
      $bindgen = @('--target', 'web', '--no-typescript', '--out-dir', $next, '--out-name', 'app')
      & wasm-bindgen @bindgen $wasm
      if ($LASTEXITCODE) { throw "wasm-bindgen failed ($LASTEXITCODE)" }
      if ($wasmOpt) {
        $wasmOptTmp = Join-Path $next 'app_bg.opt.wasm'
        $beforeBytes = (Get-Item -LiteralPath $wasmOut).Length
        $wasmOptArgs = @('-Oz', '-g', '--converge') + $wasmOptFeatures + @('-o', $wasmOptTmp, $wasmOut)
        & $wasmOpt @wasmOptArgs
        if ($LASTEXITCODE) { throw "wasm-opt failed ($LASTEXITCODE)" }
        $afterBytes = (Get-Item -LiteralPath $wasmOptTmp).Length
        Move-Item -Force -LiteralPath $wasmOptTmp -Destination $wasmOut
        $savedBytes = $beforeBytes - $afterBytes
        $savedPct = if ($beforeBytes -gt 0) { 100.0 * $savedBytes / $beforeBytes } else { 0.0 }
        Write-Host ("wasm-opt -Oz --converge: {0:N0} -> {1:N0} bytes ({2:N0} bytes, {3:N2} MB / {4:N1}% saved)" -f $beforeBytes, $afterBytes, $savedBytes, ($savedBytes / 1MB), $savedPct)
      }
      # The functions the page's warming workers compile ahead of it (`web-warm.mjs`, boot.js, warm.js), found
      # by the module's names, which a release then drops.
      $warm = @($wasmOut, (Join-Path $root 'apps/web/warm.txt'))
      if ($Dev -or $Names) { $warm += '--keep-names' }
      & $js (Join-Path $PSScriptRoot 'web-warm.mjs') @warm
      if ($LASTEXITCODE) { throw "web-warm failed ($LASTEXITCODE)" }
    }
    # The fonts the page fetches before Frame 0 (EAGER_FONT_URLS), after Frame 1 or on demand
    # (LATE_FONTS), and when a terminal attaches (TERMINAL_FONTS): all web faces ship as WOFF2
    # from apps/web/fonts/, while font licenses come from desktop.
    New-Item -ItemType Directory -Force (Join-Path $next 'fonts') | Out-Null
    Copy-Item (Join-Path $root 'apps/web/fonts/*') (Join-Path $next 'fonts') -Include '*.woff2'
    Copy-Item (Join-Path $root 'apps/desktop/assets/fonts/*') (Join-Path $next 'fonts') -Include '*-LICENSE.txt', 'OpenMono-OFL.txt'
    # The spell checker's Hunspell dictionaries (SCOWL's en_US, wooorm/dictionaries `dictionary-en`), fetched when a field first checks.
    New-Item -ItemType Directory -Force (Join-Path $next 'spell') | Out-Null
    Copy-Item (Join-Path $root 'apps/web/spell/*') (Join-Path $next 'spell') -Include '*.aff', '*.dic', '*.LICENSE.txt'
    Copy-Item (Join-Path $root 'LICENSE'), (Join-Path $root 'THIRD_PARTY_NOTICES.md') $next
    # Bundled themes catalog and About's decorative brush SVG, fetched lazily on demand.
    Copy-Item (Join-Path $root 'apps/desktop/assets/themes.json') $next
    New-Item -ItemType Directory -Force (Join-Path $next 'assets') | Out-Null
    Copy-Item (Join-Path $root 'features/settings/assets/anomaly-brush.svg.body') (Join-Path $next 'assets')
    # Every locale's messages but English, which the module carries; the page fetches the one it shows.
    & $js (Join-Path $PSScriptRoot 'web-i18n.mjs') (Join-Path $next 'i18n')
    if ($LASTEXITCODE) { throw "web-i18n failed ($LASTEXITCODE)" }
    # Lazy-fetched browser assets from upstream Rune (`rune-kit-core` math engine + KaTeX fonts,
    # and `rune-highlights` native WebAssembly syntax lexers).
    $runeKitMathDir = Join-Path $runeKitDir 'assets/math'
    $mathOut = Join-Path $next 'math'
    New-Item -ItemType Directory -Force $mathOut | Out-Null
    foreach ($mathAsset in @('ratex-math.wasm.deflate', 'katex-fonts.pack.deflate')) {
      $src = Join-Path $runeKitMathDir $mathAsset
      if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { throw "Missing rune-kit-core math asset: $src" }
      Copy-Item -LiteralPath $src -Destination (Join-Path $mathOut $mathAsset)
    }
    $runeHighlightsPkg = $meta.packages | Where-Object { $_.name -eq 'rune-highlights' } | Select-Object -First 1
    if (-not $runeHighlightsPkg) { throw 'cargo metadata did not resolve rune-highlights for highlights.wasm staging.' }
    $highlightsWasm = Join-Path (Split-Path $runeHighlightsPkg.manifest_path -Parent) 'vendor/highlights.wasm'
    if (-not (Test-Path -LiteralPath $highlightsWasm -PathType Leaf)) { throw "Missing rune-highlights wasm asset: $highlightsWasm" }
    Copy-Item -LiteralPath $highlightsWasm -Destination (Join-Path $next 'highlights.wasm')
    if (-not $companionsStaged) {
      $companionOptJobs = [System.Collections.Generic.List[hashtable]]::new()
      Stage-CompanionWasm -OptJobs $companionOptJobs
      if ($companionOptJobs.Count -gt 0) {
        Invoke-WasmOptPool -WasmOptPath $wasmOpt -Jobs $companionOptJobs
      }
      $companionsStaged = $true
    }
  } finally {
    foreach ($job in $startedCompanions) { Stop-CompanionBuild $job }
    if ($null -ne $origCargoBuildJobs) {
      $env:CARGO_BUILD_JOBS = $origCargoBuildJobs
    } else {
      Remove-Item Env:CARGO_BUILD_JOBS -ErrorAction SilentlyContinue
    }
  }
  # The sound effects the page plays when they're asked for (apps/desktop/src/workspace/system/sounds.rs).
  Copy-Item -Recurse (Join-Path $root 'apps/desktop/assets/sounds') (Join-Path $next 'sounds')
  # What a phone's Home Screen reads: the web app manifest and the app's icons (`apps/web/pwa`).
  Copy-Item -Recurse (Join-Path $root 'apps/web/pwa/*') $next
  # Extended provider marks and file-type badges omitted from `opencode-web` under
  # `rune-theme-opencode/slim-web-icons`, fetched lazily after Frame 0 (`apps/web/src/icons.rs`).
  # Staged after `apps/web/pwa/*` so `Copy-Item -Recurse` does not collide on an existing `icons/` folder.
  $runeThemePkg = $meta.packages | Where-Object { $_.name -eq 'rune-theme-opencode' } | Select-Object -First 1
  if (-not $runeThemePkg) { throw 'cargo metadata did not resolve rune-theme-opencode for icon pack staging.' }
  $runeThemeDir = Split-Path $runeThemePkg.manifest_path -Parent
  & $js (Join-Path $PSScriptRoot 'web-icons.mjs') $runeThemeDir (Join-Path $next 'icons')
  if ($LASTEXITCODE) { throw "web-icons failed ($LASTEXITCODE)" }
  # Lazy-fetched built-in plugin `.psbcpack` bytecode bundles emitted by `apps/desktop/build.rs`.
  # Normal builds require the exact `OUT_DIR` emitted by Cargo's JSON stream and persist a
  # SHA-256-bound sidecar beside `$wasm`; `-SkipCargo` requires that exact matching sidecar.
  $wasmSha256 = (Get-FileHash -LiteralPath $wasm -Algorithm SHA256).Hash.ToLowerInvariant()
  $wasmSidecar = "$wasm.web-plugins.json"
  if ($SkipCargo) {
    if (-not (Test-Path -LiteralPath $wasmSidecar -PathType Leaf)) {
      throw "Missing web plugin build sidecar '$wasmSidecar' for -SkipCargo (rebuild without -SkipCargo so plugins/*.psbcpack stay bound to $wasm)."
    }
    $sidecar = Get-Content -Raw -LiteralPath $wasmSidecar | ConvertFrom-Json
    $sidecarSha = [string]$sidecar.wasm_sha256
    if ($sidecarSha -ne $wasmSha256) {
      throw "Stale web plugin build sidecar '$wasmSidecar' (expected opencode_web.wasm SHA-256 $sidecarSha, got $wasmSha256); rebuild without -SkipCargo."
    }
    $resolvedDesktopOutDir = [string]$sidecar.out_dir
    if ([string]::IsNullOrWhiteSpace($resolvedDesktopOutDir)) {
      throw "Invalid web plugin build sidecar '$wasmSidecar': missing out_dir."
    }
  } else {
    if ([string]::IsNullOrWhiteSpace($script:opencodeDesktopOutDir)) {
      throw 'Cargo build did not emit a wasm32 build-script-executed out_dir for opencode-desktop; cannot stage plugins/*.psbcpack safely.'
    }
    $resolvedDesktopOutDir = $script:opencodeDesktopOutDir
  }
  $webPluginsDir = Join-Path $resolvedDesktopOutDir 'web-plugins'
  $pluginIndexPath = Join-Path $webPluginsDir 'index.json'
  $jsBuiltinsPath = Join-Path $resolvedDesktopOutDir 'js_builtins.rs'
  if (-not (Test-Path -LiteralPath $pluginIndexPath -PathType Leaf)) {
    throw "Missing web plugin bytecode pack index at '$pluginIndexPath' (rebuild without -SkipCargo)."
  }
  if (-not (Test-Path -LiteralPath $jsBuiltinsPath -PathType Leaf)) {
    throw "Missing generated js_builtins.rs at '$jsBuiltinsPath' (rebuild without -SkipCargo)."
  }
  $pluginIndex = @(Get-Content -Raw -LiteralPath $pluginIndexPath | ConvertFrom-Json)
  if ($pluginIndex.Count -eq 0) {
    throw "web plugin bytecode pack index is empty: $pluginIndexPath"
  }
  $pluginsOut = Join-Path $next 'plugins'
  Remove-Item -Recurse -Force $pluginsOut -ErrorAction SilentlyContinue
  New-Item -ItemType Directory -Force $pluginsOut | Out-Null
  $seenPackFiles = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
  foreach ($entry in $pluginIndex) {
    $packId = [string]$entry.id
    $packFile = [string]$entry.file
    if ($packId -notmatch '^[a-z][a-z0-9-]{0,63}$' -or $packFile -ne "$packId.psbcpack" -or -not $seenPackFiles.Add($packFile)) {
      throw "Invalid or duplicate web plugin bytecode pack entry id='$packId' file='$packFile' in $pluginIndexPath"
    }
    $packSrc = Join-Path $webPluginsDir $packFile
    if (-not (Test-Path -LiteralPath $packSrc -PathType Leaf)) {
      throw "Missing web plugin bytecode pack '$packFile' listed in $pluginIndexPath"
    }
    Copy-Item -LiteralPath $packSrc -Destination (Join-Path $pluginsOut $packFile)
  }
  $verifyPacksScript = @'
const fs = require('node:fs'), p = require('node:path');
const [stagedDir, indexPath, builtinsPath, mode, sidecarPath, wasmSha256, outDir] = process.argv.slice(1);
const MAX_PACK_BYTES = 4 * 1024 * 1024;
const MAX_PACK_MODULES = 1024;
const FNV_OFFSET = 0xcbf29ce484222325n;
const FNV_PRIME = 0x0100000001b3n;
const MASK64 = 0xffffffffffffffffn;
const ID_RE = /^[a-z][a-z0-9-]{0,63}$/;
const fail = (msg) => { console.error('web plugin packs verify failed: ' + msg); process.exit(1); };
const fnv64 = (buf) => {
  let h = FNV_OFFSET;
  for (let i = 0; i < buf.length; i++) h = ((h ^ BigInt(buf[i])) * FNV_PRIME) & MASK64;
  return h.toString(16).padStart(16, '0');
};
const index = JSON.parse(fs.readFileSync(indexPath, 'utf8'));
if (!Array.isArray(index) || index.length === 0) fail('index.json must be a non-empty array');
const builtins = fs.readFileSync(builtinsPath, 'utf8');
const blockMatch = builtins.match(/pub static PSBC_PACKS:\s*&\[\(&str,\s*&str\)\]\s*=\s*&\[([\s\S]*?)\r?\n\];/);
if (!blockMatch) fail('PSBC_PACKS not found in ' + builtinsPath);
const embedded = new Map();
for (const m of blockMatch[1].matchAll(/\("([^"]+)",\s*"([0-9a-f]{16})"\)/g)) {
  if (embedded.has(m[1])) fail('duplicate PSBC_PACKS entry: ' + m[1]);
  embedded.set(m[1], m[2]);
}
const expectedFiles = new Set();
const seenIds = new Set();
const verified = new Map();
for (const entry of index) {
  if (!entry || typeof entry.id !== 'string' || typeof entry.file !== 'string' || typeof entry.hash !== 'string') {
    fail('malformed index.json entry');
  }
  if (!ID_RE.test(entry.id)) fail('invalid plugin id: ' + entry.id);
  if (!/^[0-9a-f]{16}$/.test(entry.hash)) fail('invalid hash for ' + entry.id + ': ' + entry.hash);
  if (entry.file !== `${entry.id}.psbcpack`) {
    fail('invalid file name for ' + entry.id + ': expected ' + entry.id + '.psbcpack, got ' + entry.file);
  }
  if (seenIds.has(entry.id)) fail('duplicate index.json id: ' + entry.id);
  seenIds.add(entry.id);
  if (expectedFiles.has(entry.file)) fail('duplicate index.json file: ' + entry.file);
  if (embedded.get(entry.id) !== entry.hash) {
    fail('index.json hash mismatch vs PSBC_PACKS for ' + entry.id + ' (index=' + entry.hash + ', psbc_packs=' + embedded.get(entry.id) + ')');
  }
  expectedFiles.add(entry.file);
  const full = p.join(stagedDir, entry.file);
  if (!fs.existsSync(full)) fail('missing staged pack: ' + entry.file);
  const buf = fs.readFileSync(full);
  if (buf.length < 12 || buf.length > MAX_PACK_BYTES) fail(entry.file + ' size out of bounds: ' + buf.length);
  if (buf.subarray(0, 4).toString('ascii') !== 'PSBP') fail(entry.file + ' bad magic');
  const version = buf.readUInt32LE(4);
  if (version !== 1) fail(entry.file + ' unsupported version ' + version);
  const count = buf.readUInt32LE(8);
  if (count > MAX_PACK_MODULES) fail(entry.file + ' module count exceeds ' + MAX_PACK_MODULES + ': ' + count);
  let pos = 12;
  for (let i = 0; i < count; i++) {
    if (pos + 4 > buf.length) fail(entry.file + ' truncated path_len');
    const plen = buf.readUInt32LE(pos); pos += 4;
    if (pos + plen > buf.length) fail(entry.file + ' truncated path');
    pos += plen;
    if (pos + 4 > buf.length) fail(entry.file + ' truncated psbc_len');
    const blen = buf.readUInt32LE(pos); pos += 4;
    if (pos + blen > buf.length) fail(entry.file + ' truncated psbc');
    pos += blen;
  }
  if (pos !== buf.length) fail(entry.file + ' has trailing bytes');
  const actual = fnv64(buf);
  if (actual !== entry.hash) fail(entry.file + ' FNV-1a mismatch (expected=' + entry.hash + ', actual=' + actual + ')');
  verified.set(entry.id, actual);
}
if (embedded.size !== seenIds.size) {
  fail('PSBC_PACKS count (' + embedded.size + ') != index.json count (' + seenIds.size + ')');
}
const actualFiles = fs.readdirSync(stagedDir).sort();
for (const f of actualFiles) {
  if (!expectedFiles.has(f)) fail('unexpected extra file in staged plugins/: ' + f);
}
if (actualFiles.length !== expectedFiles.size) fail('staged file count mismatch');
const packsObj = {};
for (const id of [...verified.keys()].sort()) packsObj[id] = verified.get(id);
if (mode === 'check') {
  if (!fs.existsSync(sidecarPath)) fail('missing build sidecar: ' + sidecarPath);
  const sidecar = JSON.parse(fs.readFileSync(sidecarPath, 'utf8'));
  if (!sidecar || sidecar.wasm_sha256 !== wasmSha256) {
    fail('sidecar wasm_sha256 mismatch (rebuild without -SkipCargo)');
  }
  const pinned = sidecar.packs;
  if (!pinned || typeof pinned !== 'object' || Array.isArray(pinned)) {
    fail('sidecar missing pinned packs map (rebuild without -SkipCargo)');
  }
  const pinnedKeys = Object.keys(pinned).sort();
  const actualKeys = Object.keys(packsObj);
  if (pinnedKeys.length !== actualKeys.length || pinnedKeys.some((k, i) => k !== actualKeys[i])) {
    fail('OUT_DIR plugin pack set drifted from -SkipCargo sidecar (rebuild without -SkipCargo)');
  }
  for (const id of actualKeys) {
    if (pinned[id] !== packsObj[id]) {
      fail('OUT_DIR pack ' + id + ' hash drifted from -SkipCargo sidecar (pinned=' + pinned[id] + ', actual=' + packsObj[id] + '; rebuild without -SkipCargo)');
    }
  }
} else if (mode === 'write') {
  const payload = JSON.stringify({ wasm_sha256: wasmSha256, out_dir: outDir, packs: packsObj }) + '\n';
  const tmp = sidecarPath + '.' + process.pid + '.tmp';
  fs.writeFileSync(tmp, payload, 'utf8');
  fs.renameSync(tmp, sidecarPath);
} else {
  fail('unknown verify mode: ' + mode);
}
console.log('web plugin packs: verified ' + actualFiles.length + ' files against index.json, PSBC_PACKS, and sidecar');
'@
  $sidecarMode = if ($SkipCargo) { 'check' } else { 'write' }
  & $js -e $verifyPacksScript $pluginsOut $pluginIndexPath $jsBuiltinsPath $sidecarMode $wasmSidecar $wasmSha256 $resolvedDesktopOutDir
  if ($LASTEXITCODE) { throw "web plugin packs verification failed ($LASTEXITCODE)" }
  # The page (with its external CSP scripts, the build's id and English messages) and its service worker.
  $pageArgs = @($next)
  if ($Playground) { $pageArgs += '--playground' }
  & $js (Join-Path $PSScriptRoot 'web-page.mjs') @pageArgs
  if ($LASTEXITCODE) { throw "web-page failed ($LASTEXITCODE)" }
  # A release ships every compressible emitted asset (Wasm, JS bundles + snippets, HTML, manifest,
  # locales, fonts, and dictionaries) Brotli-11 precompressed beside itself after final page
  # generation, as a static host serves them (`web-serve.ts` sends `.br` with `Vary: Accept-Encoding`).
  # Fast-release builds (`-FastRelease` / `OPENCODE_WEB_FAST=1`) skip `.br` precompression while
  # still reporting bundle sizes and validating the raw Wasm budget below.
  if ($emitBrotli) {
    & $js (Join-Path $PSScriptRoot 'web-brotli.mjs') $next
    if ($LASTEXITCODE) { throw "brotli failed ($LASTEXITCODE)" }
  }

  if (-not $Dev) {
    # Measure and validate release budgets against the staged `$next` folder before swapping it
    # into `$Out`, so a rejected build never overwrites the previous good output.
    $inv = [System.Globalization.CultureInfo]::InvariantCulture
    $sizeOf = {
      param([string]$path)
      if (Test-Path -LiteralPath $path -PathType Leaf) { [int64](Get-Item -LiteralPath $path).Length } else { [int64]0 }
    }
    $fmtSize = {
      param([int64]$bytes)
      if ($bytes -ge 1MB) {
        [string]::Format($inv, '{0:0.00} MiB ({1:N0} B)', ($bytes / 1MB), $bytes)
      } else {
        [string]::Format($inv, '{0:0.0} KiB ({1:N0} B)', ($bytes / 1KB), $bytes)
      }
    }
    $resolveBudget = {
      param([string]$envName, [double]$defaultMiB)
      $raw = [System.Environment]::GetEnvironmentVariable($envName)
      if ([string]::IsNullOrWhiteSpace($raw)) {
        if ($Names) {
          return [pscustomobject]@{ MiB = 0.0; Bytes = [int64]0; Reason = 'disabled (-Names)' }
        }
        return [pscustomobject]@{ MiB = $defaultMiB; Bytes = [int64][Math]::Round($defaultMiB * 1MB); Reason = $null }
      }
      $parsed = 0.0
      if (-not [double]::TryParse($raw.Trim(), [System.Globalization.NumberStyles]::Float, $inv, [ref]$parsed) -or [double]::IsNaN($parsed) -or [double]::IsInfinity($parsed)) {
        throw "Invalid $envName='$raw': expected a finite number of MiB (or 0 to disable)."
      }
      if ($parsed -le 0) {
        return [pscustomobject]@{ MiB = 0.0; Bytes = [int64]0; Reason = 'disabled' }
      }
      return [pscustomobject]@{ MiB = $parsed; Bytes = [int64][Math]::Round($parsed * 1MB); Reason = $null }
    }

    $wasmRawBytes = & $sizeOf (Join-Path $next 'app_bg.wasm')
    $wasmBrPath = Join-Path $next 'app_bg.wasm.br'
    $wasmBrPresent = $emitBrotli -and (Test-Path -LiteralPath $wasmBrPath -PathType Leaf)
    # If Brotli output was skipped (incompressible fallback), budget against actual transfer bytes.
    $wasmWireBytes = if ($wasmBrPresent) { [int64](Get-Item -LiteralPath $wasmBrPath).Length } else { $wasmRawBytes }
    $wasmBrSizeText = if (-not $emitBrotli) {
      'skipped (fast-release)'
    } elseif ($wasmBrPresent) {
      & $fmtSize $wasmWireBytes
    } else {
      '{0} (missing .br; raw transfer)' -f (& $fmtSize $wasmWireBytes)
    }
    $highlightsRawBytes = & $sizeOf (Join-Path $next 'highlights.wasm')
    $highlightsBrBytes = & $sizeOf (Join-Path $next 'highlights.wasm.br')
    $mermaidRawBytes = & $sizeOf (Join-Path $next 'mermaid.wasm')
    $mermaidBrBytes = & $sizeOf (Join-Path $next 'mermaid.wasm.br')
    $spellRawBytes = & $sizeOf (Join-Path $next 'spell.wasm')
    $spellBrBytes = & $sizeOf (Join-Path $next 'spell.wasm.br')
    $terminalRawBytes = & $sizeOf (Join-Path $next 'terminal.wasm')
    $terminalBrBytes = & $sizeOf (Join-Path $next 'terminal.wasm.br')
    $eagerFontFiles = @('InterVariable.woff2', 'OpenMono-Regular.woff2', 'OpenMono-Bold.woff2')
    [int64]$eagerWoff2Bytes = 0
    foreach ($f in $eagerFontFiles) { $eagerWoff2Bytes += & $sizeOf (Join-Path $next "fonts/$f") }
    $lazyFontFiles = @('OpenMono-Italic.woff2', 'OpenMono-Icons.woff2')
    [int64]$lazyWoff2Bytes = 0
    foreach ($f in $lazyFontFiles) { $lazyWoff2Bytes += & $sizeOf (Join-Path $next "fonts/$f") }
    $iconItems = @(Get-ChildItem -LiteralPath (Join-Path $next 'icons') -Filter $(if ($emitBrotli) { '*.json.br' } else { '*.json' }) -File -ErrorAction SilentlyContinue)
    [int64]$lazyIconsBytes = 0
    foreach ($item in $iconItems) { $lazyIconsBytes += [int64]$item.Length }
    $pluginPackItems = @(Get-ChildItem -LiteralPath (Join-Path $next 'plugins') -Filter $(if ($emitBrotli) { '*.psbcpack.br' } else { '*.psbcpack' }) -File -ErrorAction SilentlyContinue)
    [int64]$lazyPluginPacksBytes = 0
    foreach ($item in $pluginPackItems) { $lazyPluginPacksBytes += [int64]$item.Length }

    # Fast-release skips fat LTO and Binaryen `wasm-opt -Oz --converge` (which normally saves ~38%),
    # so enforce a documented 50.0 MiB default raw budget (overridable via WASM_BUDGET_RAW_MB)
    # while keeping full release strict at 35.0 MiB raw and 10.75 MiB Brotli-11.
    $defaultRawBudgetMiB = if ($fastRelease) { 50.0 } else { 35.0 }
    $budgetRaw = & $resolveBudget 'WASM_BUDGET_RAW_MB' $defaultRawBudgetMiB
    $budgetBr = if ($emitBrotli) {
      & $resolveBudget 'WASM_BUDGET_BR_MB' 10.75
    } else {
      [pscustomobject]@{ MiB = 0.0; Bytes = [int64]0; Reason = 'skipped (fast-release)' }
    }


    $rawStatus = if ($budgetRaw.Bytes -le 0) { $budgetRaw.Reason } elseif ($wasmRawBytes -le $budgetRaw.Bytes) { [string]::Format($inv, '<= {0:0.00} MiB (PASS)', $budgetRaw.MiB) } else { [string]::Format($inv, '> {0:0.00} MiB (FAIL)', $budgetRaw.MiB) }
    $brStatus = if ($budgetBr.Bytes -le 0) { $budgetBr.Reason } elseif ($wasmWireBytes -le $budgetBr.Bytes) { [string]::Format($inv, '<= {0:0.00} MiB (PASS)', $budgetBr.MiB) } else { [string]::Format($inv, '> {0:0.00} MiB (FAIL)', $budgetBr.MiB) }

    $summaryTitle = if ($Playground) {
      if ($fastRelease) { '### Web Release Bundle Size (Playground, Fast-Release)' } else { '### Web Release Bundle Size (Playground)' }
    } elseif ($fastRelease) {
      '### Web Release Bundle Size (Fast-Release)'
    } else {
      '### Web Release Bundle Size'
    }
    $summaryLines = @(
      $summaryTitle,
      '',
      '| Asset | Size | Budget |',
      '| --- | ---: | ---: |',
      ('| `app_bg.wasm` (raw) | {0} | {1} |' -f (& $fmtSize $wasmRawBytes), $rawStatus),
      ('| `app_bg.wasm.br` (Brotli-11) | {0} | {1} |' -f $wasmBrSizeText, $brStatus)
    )
    if ($emitBrotli) {
      $summaryLines += @(
        ('| `highlights.wasm.br` | {0} | - |' -f (& $fmtSize $highlightsBrBytes)),
        ('| `mermaid.wasm` (raw) | {0} | - |' -f (& $fmtSize $mermaidRawBytes)),
        ('| `mermaid.wasm.br` (Brotli-11) | {0} | - |' -f (& $fmtSize $mermaidBrBytes)),
        ('| `spell.wasm` (raw) | {0} | - |' -f (& $fmtSize $spellRawBytes)),
        ('| `spell.wasm.br` (Brotli-11) | {0} | - |' -f (& $fmtSize $spellBrBytes)),
        ('| `terminal.wasm` (raw) | {0} | - |' -f (& $fmtSize $terminalRawBytes)),
        ('| `terminal.wasm.br` (Brotli-11) | {0} | - |' -f (& $fmtSize $terminalBrBytes))
      )
    } else {
      $summaryLines += @(
        ('| `highlights.wasm` (raw) | {0} | - |' -f (& $fmtSize $highlightsRawBytes)),
        ('| `mermaid.wasm` (raw) | {0} | - |' -f (& $fmtSize $mermaidRawBytes)),
        ('| `spell.wasm` (raw) | {0} | - |' -f (& $fmtSize $spellRawBytes)),
        ('| `terminal.wasm` (raw) | {0} | - |' -f (& $fmtSize $terminalRawBytes))
      )
    }
    $splitManifestOut = Join-Path $next 'split-manifest.json'
    if (Test-Path -LiteralPath $splitManifestOut -PathType Leaf) {
      $sm = Get-Content -Raw -LiteralPath $splitManifestOut | ConvertFrom-Json
      $splitFiles = [System.Collections.Generic.List[string]]::new()
      if ($null -ne $sm.shared -and -not [string]::IsNullOrWhiteSpace([string]$sm.shared.file)) {
        $splitFiles.Add([string]$sm.shared.file)
      }
      foreach ($ch in @($sm.chunks)) {
        if ($null -ne $ch -and -not [string]::IsNullOrWhiteSpace([string]$ch.file)) {
          $splitFiles.Add([string]$ch.file)
        }
      }
      [int64]$splitTotalRaw = 0
      [int64]$splitTotalBr = 0
      foreach ($sf in $splitFiles) {
        $sfRaw = & $sizeOf (Join-Path $next $sf)
        $splitTotalRaw += $sfRaw
        $sfBr = & $sizeOf (Join-Path $next "$sf.br")
        $splitTotalBr += if ($emitBrotli -and $sfBr -gt 0) { $sfBr } else { $sfRaw }
        if ($emitBrotli -and $sfBr -gt 0) {
          $summaryLines += ('| `{0}` (raw / Br-11) | {1} / {2} | - |' -f $sf, (& $fmtSize $sfRaw), (& $fmtSize $sfBr))
        } else {
          $summaryLines += ('| `{0}` (raw) | {1} | - |' -f $sf, (& $fmtSize $sfRaw))
        }
      }
      $splitSummarySize = if ($emitBrotli) {
        '{0} raw / {1} Br-11' -f (& $fmtSize $splitTotalRaw), (& $fmtSize $splitTotalBr)
      } else {
        '{0} raw' -f (& $fmtSize $splitTotalRaw)
      }
      $summaryLines += ('| Lazy split chunks ({0} files) | {1} | - |' -f $splitFiles.Count, $splitSummarySize)
    }
    $iconLabel = if ($emitBrotli) { 'icons/*.json.br' } else { 'icons/*.json' }
    $pluginPackLabel = if ($emitBrotli) { 'plugins/*.psbcpack.br' } else { 'plugins/*.psbcpack' }
    $summaryLines += @(
      ('| Eager fonts (`.woff2`, {0} faces) | {1} | - |' -f $eagerFontFiles.Count, (& $fmtSize $eagerWoff2Bytes)),
      ('| Lazy fonts (`.woff2`, {0} faces) | {1} | - |' -f $lazyFontFiles.Count, (& $fmtSize $lazyWoff2Bytes)),
      ('| Lazy icons (`{0}`, {1} files) | {2} | - |' -f $iconLabel, $iconItems.Count, (& $fmtSize $lazyIconsBytes)),
      ('| Lazy plugin packs (`{0}`, {1} files) | {2} | - |' -f $pluginPackLabel, $pluginPackItems.Count, (& $fmtSize $lazyPluginPacksBytes)),
      ''
    )
    foreach ($line in $summaryLines) { Write-Host $line }
    if (-not [string]::IsNullOrWhiteSpace($env:GITHUB_STEP_SUMMARY)) {
      try {
        Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value ($summaryLines -join "`n") -Encoding utf8 -ErrorAction Stop
      } catch {
        Write-Warning "Could not append bundle summary to GITHUB_STEP_SUMMARY ('$env:GITHUB_STEP_SUMMARY'): $($_.Exception.Message)"
      }
    }

    $budgetFailures = @()
    if ($budgetRaw.Bytes -gt 0 -and $wasmRawBytes -gt $budgetRaw.Bytes) {
      $budgetFailures += [string]::Format($inv, 'app_bg.wasm raw size {0:0.00} MiB ({1:N0} B) exceeded WASM_BUDGET_RAW_MB={2:0.00} MiB', ($wasmRawBytes / 1MB), $wasmRawBytes, $budgetRaw.MiB)
    }
    if ($emitBrotli -and $budgetBr.Bytes -gt 0 -and $wasmWireBytes -gt $budgetBr.Bytes) {
      $wireLabel = if ($wasmBrPresent) { 'app_bg.wasm.br size' } else { 'app_bg.wasm.br missing; raw transfer size' }
      $budgetFailures += [string]::Format($inv, '{0} {1:0.00} MiB ({2:N0} B) exceeded WASM_BUDGET_BR_MB={3:0.00} MiB', $wireLabel, ($wasmWireBytes / 1MB), $wasmWireBytes, $budgetBr.MiB)
    }
    if ($budgetFailures.Count -gt 0) {
      throw ("Web bundle size budget exceeded: " + ($budgetFailures -join '; '))
    }
  }
  Remove-Item -Recurse -Force $Out -ErrorAction SilentlyContinue
  Move-Item $next $Out
  $size = (Get-Item (Join-Path $Out 'app_bg.wasm')).Length
  Write-Host ("Built {0}: app_bg.wasm {1:N0} bytes. Folder: {2}" -f $buildProfile, $size, $Out)
}

if (-not $NoServe) {
  $indexPath = Join-Path $Out 'index.html'
  if (-not (Test-Path $indexPath)) { throw "Nothing built in $Out yet: run without -NoBuild first." }
  $indexHtml = Get-Content -Raw $indexPath
  if ($indexHtml -match '<script id="page" type="application/json">(.*?)</script>') {
    $pageMeta = $Matches[1] | ConvertFrom-Json
    $stagedPlayground = [bool]($pageMeta.PSObject.Properties['playground'] -and $pageMeta.playground -eq $true)
    if ($stagedPlayground -ne [bool]$Playground) {
      $want = if ($Playground) { 'playground' } else { 'production' }
      $have = if ($stagedPlayground) { 'playground' } else { 'production' }
      throw "Staged folder $Out was built in $have mode, not $want mode; re-run without -NoBuild or pick the matching folder."
    }
  }
  if ($Playground) {
    Write-Host "Serving playground $Out on http://127.0.0.1:$Port/ (?scene=streaming | ?story=Composer/Composer; Ctrl+C stops it)"
  } else {
    Write-Host "Serving $Out on http://127.0.0.1:$Port/ (Ctrl+C stops it)"
  }
  & bun (Join-Path $PSScriptRoot 'web-serve.ts') $Out $Port
}
