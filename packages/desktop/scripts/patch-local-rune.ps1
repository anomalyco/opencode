<#
.SYNOPSIS
  Emit a Cargo `--config` patch redirecting `anomalyco/rune` to a local checkout.

.DESCRIPTION
  Generates `[patch."https://github.com/anomalyco/rune"]` pointing every transitive Rune crate
  referenced by `packages/desktop/Cargo.lock` (including crates outside `crates/`, such as
  `themes/opencode` -> `rune-theme-opencode`, and renamed direct deps such as `rune-kit` ->
  `rune-kit-core`) at a fixed-path local `anomalyco/rune` checkout.

  Leaves tracked `Cargo.toml` and `.cargo/config.toml` untouched. In emit-only mode `Cargo.lock`
  is also untouched unless `-SnapshotLock` is passed. When Cargo arguments are supplied, the
  script snapshots `Cargo.lock` to `target/Cargo.lock.pre-rune-patch` (without overwriting an
  existing backup unless `-Force` is set), runs `cargo --config <Out> <args...>`, and restores
  `Cargo.lock` and environment variables in `finally`.

  Verifies that `-RunePath`'s git `HEAD` matches `Cargo.lock`'s pinned `anomalyco/rune` revision
  unless `-AllowMismatch` is passed.

.EXAMPLE
  pwsh scripts/patch-local-rune.ps1 -RunePath ..\rune
  pwsh scripts/patch-local-rune.ps1 -RunePath ..\rune -Sccache -- check -p opencode-desktop
  pwsh scripts/patch-local-rune.ps1 -RunePath ..\rune -AllowMismatch -Out target\rune.toml
  pwsh scripts/patch-local-rune.ps1 -RunePath ..\rune -Check
  pwsh scripts/patch-local-rune.ps1 -Restore
#>
# Parse $Args manually instead of declaring param(...) so `pwsh scripts/patch-local-rune.ps1 ... -- check -p ...`
# does not trigger PowerShell -File's ambiguous-parameter error on `--` or `-p`.
$ErrorActionPreference = 'Stop'

$RuneRepoUrl = 'https://github.com/anomalyco/rune'
$PsychoRepoUrl = 'https://github.com/anomalyco/psychoscript'
$Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$PathCmp = if ($env:OS -eq 'Windows_NT') { [System.StringComparison]::OrdinalIgnoreCase } else { [System.StringComparison]::Ordinal }
$PathComparer = if ($env:OS -eq 'Windows_NT') { [System.StringComparer]::OrdinalIgnoreCase } else { [System.StringComparer]::Ordinal }
$DirSep = [System.IO.Path]::DirectorySeparatorChar

function Write-Usage {
  @'
Usage:
  pwsh scripts/patch-local-rune.ps1 [options] [-- <cargo args...>]

Options:
  -RunePath <path>   Local anomalyco/rune checkout (default: $env:RUNE).
  -Out <path>        Output TOML file (default: packages/desktop/target/local-rune-patch.toml).
  -AllWorkspace      Patch all non-example Rune workspace members (crates/ + themes/) instead of only Cargo.lock crates.
  -AllowMismatch     Warn instead of failing when -RunePath HEAD differs from Cargo.lock's Rune rev.
  -Sccache           Append workspace (/w) and Rune (/r) remaps safely using cargo-sccache.ps1.
  -SnapshotLock      Snapshot Cargo.lock to target/Cargo.lock.pre-rune-patch in emit-only mode.
  -Check             Exit 0 if -Out already matches the generated TOML, 1 otherwise (writes nothing).
  -Restore           Restore Cargo.lock from target/Cargo.lock.pre-rune-patch and remove -Out.
  -Force             Overwrite an existing backup on snapshot, or overwrite an altered Cargo.lock on -Restore.
  -Help              Show this message.
'@ | Write-Output
}

function Fail([string]$Message) {
  [Console]::Error.WriteLine("patch-local-rune: $Message")
  exit 1
}

function Read-OptionValue([string]$Name, [bool]$HasInline, [string]$Inline, [ref]$Index, [object[]]$RawArgs) {
  if ($HasInline) { return $Inline }
  if ($Index.Value + 1 -ge $RawArgs.Count) {
    Fail "missing value for $Name."
  }
  $Index.Value++
  return [string]$RawArgs[$Index.Value]
}

function Assert-NoSwitchValue([string]$Name, [bool]$HasColon, [int]$Index, [object[]]$RawArgs) {
  # `pwsh -File` strips `:` from `-Switch:false` / `-Switch:$false` and appends a boxed [bool] token;
  # interactive `&` keeps the trailing `:` on the switch token itself.
  $hasBoolNext = ($Index + 1 -lt $RawArgs.Count) -and ($RawArgs[$Index + 1] -is [bool])
  if ($HasColon -or $hasBoolNext) {
    Fail "$Name is a switch and does not accept a ':' value (omit it to disable)."
  }
}

$RunePath = $env:RUNE
$Out = ''
$AllWorkspace = $false
$AllowMismatch = $false
$Sccache = $false
$SnapshotLock = $false
$Check = $false
$Restore = $false
$Force = $false
$CargoArgs = [System.Collections.Generic.List[string]]::new()

for ($i = 0; $i -lt $Args.Count; $i++) {
  $tok = [string]$Args[$i]
  if ($tok -eq '--') {
    for ($j = $i + 1; $j -lt $Args.Count; $j++) { $CargoArgs.Add([string]$Args[$j]) }
    break
  }
  if (-not $tok.StartsWith('-')) {
    for ($j = $i; $j -lt $Args.Count; $j++) { $CargoArgs.Add([string]$Args[$j]) }
    break
  }

  $optName = $tok
  $hasColon = $false
  $hasInline = $false
  $inlineVal = ''
  $colon = $tok.IndexOf(':')
  if ($colon -gt 0) {
    $hasColon = $true
    $optName = $tok.Substring(0, $colon)
    $after = $tok.Substring($colon + 1)
    # In interactive `& script.ps1 -Opt:val`, PowerShell splits `-Opt:` and `val` into two tokens.
    if ($after.Length -gt 0) { $hasInline = $true; $inlineVal = $after }
  }

  switch ($optName) {
    '-RunePath'      { $RunePath = Read-OptionValue '-RunePath' $hasInline $inlineVal ([ref]$i) $Args }
    '-Out'           { $Out = Read-OptionValue '-Out' $hasInline $inlineVal ([ref]$i) $Args }
    '-AllWorkspace'  { Assert-NoSwitchValue '-AllWorkspace' $hasColon $i $Args; $AllWorkspace = $true }
    '-AllowMismatch' { Assert-NoSwitchValue '-AllowMismatch' $hasColon $i $Args; $AllowMismatch = $true }
    '-Sccache'       { Assert-NoSwitchValue '-Sccache' $hasColon $i $Args; $Sccache = $true }
    '-SnapshotLock'  { Assert-NoSwitchValue '-SnapshotLock' $hasColon $i $Args; $SnapshotLock = $true }
    '-Check'         { Assert-NoSwitchValue '-Check' $hasColon $i $Args; $Check = $true }
    '-Restore'       { Assert-NoSwitchValue '-Restore' $hasColon $i $Args; $Restore = $true }
    '-Force'         { Assert-NoSwitchValue '-Force' $hasColon $i $Args; $Force = $true }
    '-Help'          { Assert-NoSwitchValue '-Help' $hasColon $i $Args; Write-Usage; exit 0 }
    '-h'             { Assert-NoSwitchValue '-h' $hasColon $i $Args; Write-Usage; exit 0 }
    '--help'         { Assert-NoSwitchValue '--help' $hasColon $i $Args; Write-Usage; exit 0 }
    default          { Fail "unknown option '$tok' (pass '--' before Cargo flags starting with '-')." }
  }
}

$callerCwd = (Get-Location).ProviderPath
$root = (Resolve-Path -LiteralPath (Split-Path $PSScriptRoot -Parent)).ProviderPath.TrimEnd('\', '/')
$targetDir = Join-Path $root 'target'
$lockPath = Join-Path $root 'Cargo.lock'
$manifestPath = Join-Path $root 'Cargo.toml'
$repoCargoCfg = Join-Path (Join-Path $root '.cargo') 'config.toml'
$backupPath = Join-Path $targetDir 'Cargo.lock.pre-rune-patch'

$outFull = if ([string]::IsNullOrWhiteSpace($Out)) {
  Join-Path $targetDir 'local-rune-patch.toml'
} else {
  [System.IO.Path]::GetFullPath($Out, $callerCwd)
}

function Test-BytesEqual([string]$PathA, [string]$PathB) {
  $a = [System.IO.File]::ReadAllBytes($PathA)
  $b = [System.IO.File]::ReadAllBytes($PathB)
  if ($a.Length -ne $b.Length) { return $false }
  for ($k = 0; $k -lt $a.Length; $k++) {
    if ($a[$k] -ne $b[$k]) { return $false }
  }
  return $true
}

function Extract-GitRev([string]$Source) {
  if ($Source -match '#([0-9a-fA-F]{40})$') { return $Matches[1].ToLowerInvariant() }
  if ($Source -match '[?&]rev=([0-9a-fA-F]{40})(?:[&#]|$)') { return $Matches[1].ToLowerInvariant() }
  return $null
}

function Read-CargoLockInfo([string]$Path) {
  $runeRevs = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
  $runeNames = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
  $psychoRevs = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
  $runePrefixRe = '^git\+' + [regex]::Escape($RuneRepoUrl) + '(?:[?#]|$)'
  $psychoPrefixRe = '^git\+' + [regex]::Escape($PsychoRepoUrl) + '(?:[?#]|$)'

  function Record-LockPkg([string]$PkgName, [string]$PkgSource) {
    if (-not $PkgName -or -not $PkgSource) { return }
    if ($PkgSource -match $runePrefixRe) {
      [void]$runeNames.Add($PkgName)
      $rev = Extract-GitRev $PkgSource
      if ($rev) { [void]$runeRevs.Add($rev) }
    } elseif ($PkgSource -match $psychoPrefixRe) {
      $rev = Extract-GitRev $PkgSource
      if ($rev) { [void]$psychoRevs.Add($rev) }
    }
  }

  $inPkg = $false
  $curName = $null
  $curSource = $null
  foreach ($line in [System.IO.File]::ReadLines($Path)) {
    if ($line -eq '[[package]]') {
      if ($inPkg) { Record-LockPkg $curName $curSource }
      $curName = $null
      $curSource = $null
      $inPkg = $true
    } elseif ($line.StartsWith('[')) {
      if ($inPkg) { Record-LockPkg $curName $curSource }
      $curName = $null
      $curSource = $null
      $inPkg = $false
    } elseif ($inPkg) {
      if ($line -match '^name\s*=\s*"([^"]+)"') {
        $curName = $Matches[1]
      } elseif ($line -match '^source\s*=\s*"([^"]+)"') {
        $curSource = $Matches[1]
      }
    }
  }
  if ($inPkg) { Record-LockPkg $curName $curSource }

  return @{
    RuneNames  = @($runeNames | Sort-Object)
    RuneRevs   = @($runeRevs | Sort-Object)
    PsychoRevs = @($psychoRevs | Sort-Object)
  }
}

function Strip-TomlComment([string]$Line) {
  $quote = ''
  for ($k = 0; $k -lt $Line.Length; $k++) {
    $ch = $Line[$k]
    if ($quote) {
      if ($quote -eq '"' -and $ch -eq '\') { $k++; continue }
      if ($ch -eq $quote) { $quote = '' }
      continue
    }
    if ($ch -eq '"' -or $ch -eq "'") { $quote = $ch; continue }
    if ($ch -eq '#') { return $Line.Substring(0, $k) }
  }
  return $Line
}

function Get-BracketDelta([string]$Text) {
  $quote = ''
  $delta = 0
  for ($k = 0; $k -lt $Text.Length; $k++) {
    $ch = $Text[$k]
    if ($quote) {
      if ($quote -eq '"' -and $ch -eq '\') { $k++; continue }
      if ($ch -eq $quote) { $quote = '' }
      continue
    }
    if ($ch -eq '"' -or $ch -eq "'") { $quote = $ch; continue }
    if ($ch -eq '[') { $delta++ } elseif ($ch -eq ']') { $delta-- }
  }
  return $delta
}

function Parse-TomlStringArray([string]$Text) {
  $items = [System.Collections.Generic.List[string]]::new()
  foreach ($m in [regex]::Matches($Text, '"((?:\\.|[^"\\])*)"|''([^'']*)''')) {
    if ($m.Groups[1].Success) {
      $items.Add(($m.Groups[1].Value -replace '\\"', '"' -replace '\\\\', '\'))
    } else {
      $items.Add($m.Groups[2].Value)
    }
  }
  return $items.ToArray()
}

function Read-WorkspaceManifest([string]$ManifestFile) {
  $inWorkspace = $false
  $activeKey = $null
  $buf = ''
  $depth = 0
  $members = [string[]]@()
  $exclude = [string[]]@()
  $psychoRev = $null
  $hasWorkspace = $false
  $psychoUrlEsc = [regex]::Escape($PsychoRepoUrl)

  foreach ($raw in [System.IO.File]::ReadLines($ManifestFile)) {
    $line = Strip-TomlComment $raw
    $trimmed = $line.Trim()
    if (-not $trimmed) { continue }

    if ($activeKey) {
      $buf += "`n" + $line
      $depth += Get-BracketDelta $line
      if ($depth -le 0) {
        $parsed = @(Parse-TomlStringArray $buf)
        if ($activeKey -eq 'members') { $members = $parsed } else { $exclude = $parsed }
        $activeKey = $null
        $buf = ''
        $depth = 0
      }
      continue
    }

    if ($trimmed -match '^\[([^\]]+)\]$') {
      $section = $Matches[1].Trim()
      $inWorkspace = ($section -eq 'workspace')
      if ($inWorkspace) { $hasWorkspace = $true }
      continue
    }

    if ($inWorkspace -and $trimmed -match '^(members|exclude)\s*=\s*(.*)$') {
      $key = $Matches[1]
      $rest = $Matches[2]
      $d = Get-BracketDelta $rest
      if ($d -le 0) {
        $parsed = @(Parse-TomlStringArray $rest)
        if ($key -eq 'members') { $members = $parsed } else { $exclude = $parsed }
      } else {
        $activeKey = $key
        $buf = $rest
        $depth = $d
      }
      continue
    }

    if (-not $psychoRev -and $trimmed -match '^psychoscript\s*=' -and $trimmed -match $psychoUrlEsc -and $trimmed -match '\brev\s*=\s*["'']([0-9a-fA-F]{40})["'']') {
      $psychoRev = $Matches[1].ToLowerInvariant()
    }
  }

  return @{
    HasWorkspace = $hasWorkspace
    Members      = $members
    Exclude      = $exclude
    PsychoRev    = $psychoRev
  }
}

function Read-PackageName([string]$CargoTomlPath) {
  $inPkg = $false
  foreach ($raw in [System.IO.File]::ReadLines($CargoTomlPath)) {
    $trimmed = (Strip-TomlComment $raw).Trim()
    if (-not $trimmed) { continue }
    if ($trimmed -match '^\[([^\]]+)\]$') {
      if ($inPkg) { break }
      $inPkg = ($Matches[1].Trim() -eq 'package')
      continue
    }
    if ($inPkg -and $trimmed -match '^name\s*=\s*(?:"([^"]+)"|''([^'']+)'')\s*$') {
      if ($Matches[1]) { return $Matches[1] }
      return $Matches[2]
    }
  }
  return $null
}

function Resolve-WorkspaceDirs([string]$BaseDir, [string[]]$Patterns, [string[]]$Excludes) {
  $normExcludes = @($Excludes | Where-Object { $_ } | ForEach-Object { ($_.Replace('\', '/')).TrimEnd('/') })
  $seen = [System.Collections.Generic.HashSet[string]]::new($PathComparer)
  $dirs = [System.Collections.Generic.List[string]]::new()
  foreach ($pat in $Patterns) {
    $norm = ($pat.Replace('\', '/')).TrimEnd('/')
    if (-not $norm) { continue }
    $candidates = if ($norm -match '[*?\[]') {
      @(Get-ChildItem -Path (Join-Path ([System.Management.Automation.WildcardPattern]::Escape($BaseDir)) $norm) -Directory -ErrorAction SilentlyContinue | ForEach-Object { $_.FullName })
    } else {
      $full = Join-Path $BaseDir $norm
      if (Test-Path -LiteralPath $full -PathType Container) { @($full) } else { @() }
    }
    foreach ($c in $candidates) {
      $rel = [System.IO.Path]::GetRelativePath($BaseDir, $c).Replace('\', '/').TrimEnd('/')
      $excluded = $false
      foreach ($ex in $normExcludes) {
        if ($rel -eq $ex -or $rel.StartsWith("$ex/", $PathCmp) -or $rel -like $ex) {
          $excluded = $true
          break
        }
      }
      if (-not $excluded -and $seen.Add($rel)) {
        $dirs.Add($rel)
      }
    }
  }
  return $dirs.ToArray()
}

function Read-ManifestRuneRevs([string]$ManifestFile) {
  $revs = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
  $urlEsc = [regex]::Escape($RuneRepoUrl)
  foreach ($raw in [System.IO.File]::ReadLines($ManifestFile)) {
    $trimmed = (Strip-TomlComment $raw).Trim()
    if (-not $trimmed) { continue }
    if ($trimmed -match "git\s*=\s*[`"']$urlEsc[`"']" -and $trimmed -match '\brev\s*=\s*["'']([0-9a-fA-F]{40})["'']') {
      [void]$revs.Add($Matches[1].ToLowerInvariant())
    }
  }
  return @($revs | Sort-Object)
}

function Assert-SafeOutPath([string]$Candidate) {
  foreach ($protected in @($manifestPath, $lockPath, $repoCargoCfg, $backupPath)) {
    if ([string]::Equals($Candidate, $protected, $PathCmp)) {
      Fail "refusing to overwrite protected file '$Candidate'."
    }
  }
}

function New-CargoLockSnapshot {
  if (-not (Test-Path -LiteralPath $lockPath)) {
    Fail "missing lockfile at '$lockPath'."
  }
  if ((Test-Path -LiteralPath $backupPath) -and (-not $Force)) {
    return $false
  }
  [void][System.IO.Directory]::CreateDirectory([System.IO.Path]::GetDirectoryName($backupPath))
  [System.IO.File]::Copy($lockPath, $backupPath, $true)
  return $true
}

if ($Restore) {
  if ($Check -or $AllWorkspace -or $SnapshotLock -or $Sccache -or $CargoArgs.Count -gt 0) {
    Fail '-Restore cannot be combined with -Check, -AllWorkspace, -SnapshotLock, -Sccache, or Cargo arguments.'
  }
  Assert-SafeOutPath $outFull
  $didWork = $false
  if (Test-Path -LiteralPath $backupPath) {
    if (-not (Test-Path -LiteralPath $lockPath)) {
      [System.IO.File]::Copy($backupPath, $lockPath, $true)
      [System.IO.File]::Delete($backupPath)
      Write-Output "patch-local-rune: restored Cargo.lock from $backupPath."
    } elseif (Test-BytesEqual $lockPath $backupPath) {
      [System.IO.File]::Delete($backupPath)
      Write-Output "patch-local-rune: Cargo.lock already matches backup; removed $backupPath."
    } else {
      $curInfo = Read-CargoLockInfo $lockPath
      if ((-not $Force) -and $curInfo.RuneNames.Count -gt 0) {
        Fail "Cargo.lock differs from $backupPath and still contains anomalyco/rune git sources; pass -Force to overwrite."
      }
      [System.IO.File]::Copy($backupPath, $lockPath, $true)
      [System.IO.File]::Delete($backupPath)
      Write-Output "patch-local-rune: restored Cargo.lock from $backupPath."
    }
    $didWork = $true
  }
  if (Test-Path -LiteralPath $outFull) {
    [System.IO.File]::Delete($outFull)
    Write-Output "patch-local-rune: removed $outFull."
    $didWork = $true
  }
  if (-not $didWork) {
    Write-Output 'patch-local-rune: nothing to restore.'
  }
  exit 0
}

if ($Check -and ($CargoArgs.Count -gt 0 -or $SnapshotLock)) {
  Fail '-Check cannot be combined with -SnapshotLock or Cargo arguments.'
}

if ([string]::IsNullOrWhiteSpace($RunePath)) {
  Fail 'pass -RunePath <path> or set RUNE to your local anomalyco/rune checkout.'
}
if (-not (Test-Path -LiteralPath $RunePath -PathType Container)) {
  Fail "Rune checkout directory does not exist: '$RunePath'."
}
$runeNative = (Resolve-Path -LiteralPath $RunePath).ProviderPath.TrimEnd('\', '/')
$runeManifest = Join-Path $runeNative 'Cargo.toml'
if (-not (Test-Path -LiteralPath $runeManifest -PathType Leaf)) {
  Fail "missing Cargo.toml at '$runeManifest'."
}
if (-not (Test-Path -LiteralPath $lockPath -PathType Leaf)) {
  Fail "missing Cargo.lock at '$lockPath'."
}

$lockSourcePath = $lockPath
$lockInfo = Read-CargoLockInfo $lockPath
if ($lockInfo.RuneNames.Count -eq 0 -and (Test-Path -LiteralPath $backupPath -PathType Leaf)) {
  $backupInfo = Read-CargoLockInfo $backupPath
  if ($backupInfo.RuneNames.Count -gt 0) {
    Write-Warning "patch-local-rune: Cargo.lock has no anomalyco/rune git sources; reading pinned crate list from backup $backupPath."
    $lockSourcePath = $backupPath
    $lockInfo = $backupInfo
  }
}
if ($lockInfo.RuneNames.Count -eq 0) {
  Fail "no anomalyco/rune git packages found in '$lockSourcePath'."
}
if ($lockInfo.RuneRevs.Count -ne 1) {
  Fail "expected exactly 1 anomalyco/rune revision in '$lockSourcePath', found $($lockInfo.RuneRevs.Count): $($lockInfo.RuneRevs -join ', ')."
}
$lockRev = $lockInfo.RuneRevs[0]

$manifestRevs = @(Read-ManifestRuneRevs $manifestPath)
if ($manifestRevs.Count -eq 1 -and $manifestRevs[0] -cne $lockRev) {
  Write-Warning "patch-local-rune: Cargo.toml pins Rune $($manifestRevs[0]) while Cargo.lock has $lockRev."
} elseif ($manifestRevs.Count -gt 1) {
  Write-Warning "patch-local-rune: Cargo.toml pins multiple Rune revisions: $($manifestRevs -join ', ')."
}

$runeHead = $null
if (Get-Command git -ErrorAction SilentlyContinue) {
  $headOut = (& git -C $runeNative rev-parse HEAD 2>$null) -join ''
  if ($LASTEXITCODE -eq 0 -and $headOut.Trim() -match '^[0-9a-fA-F]{40}$') {
    $runeHead = $headOut.Trim().ToLowerInvariant()
  }
}
if (-not $runeHead) {
  if ($AllowMismatch) {
    Write-Warning "patch-local-rune: could not read git HEAD for '$runeNative'; continuing because -AllowMismatch is set."
  } else {
    Fail "could not verify git HEAD for '$runeNative' against Cargo.lock rev $lockRev (pass -AllowMismatch to override)."
  }
} elseif ($runeHead -cne $lockRev) {
  if ($AllowMismatch) {
    Write-Warning "patch-local-rune: Rune HEAD ($runeHead) differs from Cargo.lock rev ($lockRev); continuing because -AllowMismatch is set."
  } else {
    Fail "Rune HEAD ($runeHead) does not match Cargo.lock rev ($lockRev); check out $lockRev or pass -AllowMismatch."
  }
}

$ws = Read-WorkspaceManifest $runeManifest
if (-not $ws.HasWorkspace) {
  Fail "'$runeManifest' does not declare a [workspace] table."
}
if ($ws.PsychoRev -and $lockInfo.PsychoRevs.Count -gt 0 -and ($lockInfo.PsychoRevs -notcontains $ws.PsychoRev)) {
  Write-Warning "patch-local-rune: Rune workspace pins psychoscript $($ws.PsychoRev), while Cargo.lock has $($lockInfo.PsychoRevs -join ', ')."
}

$allMemberRels = @(Resolve-WorkspaceDirs -BaseDir $runeNative -Patterns $ws.Members -Excludes $ws.Exclude)
$libMemberRels = [System.Collections.Generic.List[string]]::new()
$extraMemberRels = [System.Collections.Generic.List[string]]::new()
foreach ($rel in $allMemberRels) {
  if ($rel.StartsWith('examples/', $PathCmp) -or $rel.StartsWith('www/', $PathCmp)) {
    $extraMemberRels.Add($rel)
  } else {
    $libMemberRels.Add($rel)
  }
}

$pkgToRel = @{}
$duplicates = @{}
function Register-MemberRels([string[]]$Rels) {
  foreach ($rel in $Rels) {
    $mf = Join-Path (Join-Path $runeNative $rel) 'Cargo.toml'
    if (-not (Test-Path -LiteralPath $mf -PathType Leaf)) { continue }
    $name = Read-PackageName $mf
    if (-not $name) { continue }
    if ($script:pkgToRel.ContainsKey($name)) {
      if (-not $script:duplicates.ContainsKey($name)) {
        $script:duplicates[$name] = [System.Collections.Generic.List[string]]::new()
        $script:duplicates[$name].Add($script:pkgToRel[$name])
      }
      $script:duplicates[$name].Add($rel)
    } else {
      $script:pkgToRel[$name] = $rel
    }
  }
}

Register-MemberRels $libMemberRels.ToArray()
$missing = @($lockInfo.RuneNames | Where-Object { -not $pkgToRel.ContainsKey($_) })
if ($missing.Count -gt 0) {
  Register-MemberRels $extraMemberRels.ToArray()
  $missing = @($lockInfo.RuneNames | Where-Object { -not $pkgToRel.ContainsKey($_) })
}
if ($missing.Count -gt 0) {
  Fail "missing $($missing.Count) Cargo.lock Rune crate(s) in '$runeNative': $($missing -join ', ')."
}

$selectedNames = if ($AllWorkspace) {
  $set = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
  foreach ($n in $pkgToRel.Keys) { [void]$set.Add($n) }
  foreach ($n in $lockInfo.RuneNames) { [void]$set.Add($n) }
  @($set | Sort-Object)
} else {
  $lockInfo.RuneNames
}

$dupSelected = @($selectedNames | Where-Object { $duplicates.ContainsKey($_) })
if ($dupSelected.Count -gt 0) {
  $detail = ($dupSelected | ForEach-Object { "$_ ($($duplicates[$_] -join ', '))" }) -join '; '
  Fail "duplicate Rune workspace package names: $detail."
}

. (Join-Path $PSScriptRoot 'cargo-sccache.ps1')

$sc = $null
if ($Sccache) {
  # Keep /w then /r deterministic across worktrees; only swap if $root lives inside $runeNative
  # so rustc's last-match-wins --remap-path-prefix still maps workspace paths to /w.
  $remaps = @(
    @{ From = $root; To = '/w' },
    @{ From = $runeNative; To = '/r' }
  )
  if ($root.StartsWith("$runeNative$DirSep", $PathCmp)) {
    $remaps = @(
      @{ From = $runeNative; To = '/r' },
      @{ From = $root; To = '/w' }
    )
  }
  Push-Location -LiteralPath $root
  try {
    $sc = Resolve-CargoSccache -Caller 'patch-local-rune' -Remaps $remaps
  } finally {
    Pop-Location
  }
  if ($sc.Applied -and (-not $sc.HasAllowIncremental)) {
    Write-Warning 'patch-local-rune: SCCACHE_ALLOW_INCREMENTAL is not set; Cargo builds [patch] path dependencies incrementally under dev/dev-fast, which sccache skips by default. Set SCCACHE_ALLOW_INCREMENTAL=cache (sccache >= 0.21) or pass --config profile.dev.incremental=false (perf/release-quick/release already set incremental = false).'
  }
}

$modeLabel = if ($AllWorkspace) { 'all-workspace' } else { 'Cargo.lock' }
$runeForward = $runeNative.Replace('\', '/')
$lines = [System.Collections.Generic.List[string]]::new()
$lines.Add('# Generated by packages/desktop/scripts/patch-local-rune.ps1 - do not commit.')
$lines.Add("# Mode: $modeLabel ($($selectedNames.Count) crates) | Rune rev: $lockRev")
$lines.Add('')
$lines.Add("[patch.$(Format-TomlString $RuneRepoUrl)]")
foreach ($name in $selectedNames) {
  $cratePath = "$runeForward/$($pkgToRel[$name])"
  $lines.Add("$(Format-TomlKey $name) = { path = $(Format-TomlString $cratePath) }")
}
if ($null -ne $sc -and $sc.Rustflags.Count -gt 0) {
  $lines.Add('')
  $lines.Add("[target.$(Format-TomlKey $sc.HostTriple)]")
  $lines.Add('rustflags = [')
  foreach ($flag in $sc.Rustflags) {
    $lines.Add("  $(Format-TomlString $flag),")
  }
  $lines.Add(']')
}
$content = ($lines -join "`n") + "`n"

if ($Check) {
  if (-not (Test-Path -LiteralPath $outFull -PathType Leaf)) {
    Fail "$outFull does not exist; re-run without -Check to generate it."
  }
  $existing = [System.IO.File]::ReadAllText($outFull, $Utf8NoBom)
  if ($existing -cne $content) {
    Fail "$outFull is out of date; re-run without -Check to regenerate it."
  }
  Write-Output "patch-local-rune: $outFull is up to date ($($selectedNames.Count) crates)."
  exit 0
}

Assert-SafeOutPath $outFull
$parentDir = [System.IO.Path]::GetDirectoryName($outFull)
if ($parentDir) { [void][System.IO.Directory]::CreateDirectory($parentDir) }
$wrote = $true
if (Test-Path -LiteralPath $outFull -PathType Leaf) {
  $existing = [System.IO.File]::ReadAllText($outFull, $Utf8NoBom)
  if ($existing -ceq $content) { $wrote = $false }
}
if ($wrote) {
  [System.IO.File]::WriteAllText($outFull, $content, $Utf8NoBom)
}

if ($CargoArgs.Count -eq 0) {
  $verb = if ($wrote) { 'wrote' } else { 'up to date' }
  Write-Output "patch-local-rune: $verb $outFull ($($selectedNames.Count) crates)."
  if ($SnapshotLock) {
    $created = New-CargoLockSnapshot
    if ($created) {
      Write-Output "patch-local-rune: snapshotted Cargo.lock to $backupPath (run with -Restore after cargo finishes)."
    } else {
      Write-Warning "patch-local-rune: keeping existing Cargo.lock backup at $backupPath (pass -Force to overwrite)."
    }
  }
  if ($null -ne $sc -and $sc.Applied) {
    Write-Output "patch-local-rune: set SCCACHE_BASEDIRS=$($sc.Basedirs)"
    Write-Output "patch-local-rune: set SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS=$($sc.Verbatim)"
    Write-Output 'patch-local-rune: or pass `-- <cargo args...>` to apply and restore these automatically.'
  }
  exit 0
}

foreach ($a in $CargoArgs) {
  if ($a -eq '--') { break }
  if ($a -eq '--locked') {
    Write-Warning 'patch-local-rune: --locked was passed; Cargo rejects --locked when [patch] overrides git dependencies.'
    break
  }
}

$createdBackup = $false
$sccacheState = $null
Push-Location -LiteralPath $root
try {
  $createdBackup = New-CargoLockSnapshot
  if (-not $createdBackup) {
    Write-Warning "patch-local-rune: keeping existing Cargo.lock backup at $backupPath; Cargo.lock will not be auto-restored on exit (run with -Restore when finished)."
  }
  if ($null -ne $sc) {
    $sccacheState = Enter-CargoSccacheEnv -Config $sc
  }
  $finalArgs = @('--config', $outFull) + $CargoArgs.ToArray()
  & cargo @finalArgs
  exit $LASTEXITCODE
} finally {
  if ($null -ne $sccacheState) {
    Exit-CargoSccacheEnv -State $sccacheState
  }
  if ($createdBackup -and (Test-Path -LiteralPath $backupPath -PathType Leaf)) {
    if ((Test-Path -LiteralPath $lockPath -PathType Leaf) -and (Test-BytesEqual $lockPath $backupPath)) {
      [System.IO.File]::Delete($backupPath)
    } else {
      [System.IO.File]::Copy($backupPath, $lockPath, $true)
      [System.IO.File]::Delete($backupPath)
    }
  }
  Pop-Location
}
