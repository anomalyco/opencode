# sign-windows-archive.ps1: shared release-boundary unpack/allowlist preflight (-Mode Unpack) and
# Authenticode verification + deterministic .tar.zst/.zip packing (-Mode Pack) for Windows artifacts.
[CmdletBinding()]
param(
  [Parameter(Mandatory)][ValidateSet('Unpack', 'Pack', 'UnpackEngines', 'PackEngines', 'UnpackDesktop', 'PackDesktop', 'StageSetup', 'PackSetup')][string]$Mode,
  [string]$StageDir = '',
  [string]$BundleRoot = '',
  [string]$InputArchive = '',
  [ValidateSet('', 'x64', 'arm64')][string]$Arch = '',
  [string[]]$AllowPE = @(),
  [string[]]$OptionalPE = @(),
  [string[]]$AllowData = @(),
  [switch]$AllowLocales,
  [switch]$AllowI18n,
  [switch]$AllowAnyData,
  [string]$RequireMinStackExe = '',
  [string]$OverlayFrom = '',
  [string]$OutTarZst = '',
  [string]$OutZip = '',
  [string]$Publisher = 'Anomaly Innovations, Inc https://anoma.ly/'
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem

function Assert-NoReparse([string]$Path) {
  if (((Get-Item -LiteralPath $Path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw "Unexpected reparse point: $Path"
  }
  foreach ($item in @(Get-ChildItem -LiteralPath $Path -Recurse -Force)) {
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
      throw "Unexpected reparse point: $($item.FullName)"
    }
  }
}

if ($Mode -eq 'UnpackEngines') {
  $cefData = @('CREDITS.html','LICENSE.txt','chrome_100_percent.pak','chrome_200_percent.pak','icudtl.dat','resources.pak','v8_context_snapshot.bin')
  foreach ($a in 'x64', 'arm64') {
    $in = Join-Path $env:RUNNER_TEMP "in\build-engines-windows-$a"
    if ($env:BROWSER_CEF -eq 'true') {
      & $PSCommandPath -Mode Unpack -Arch $a -BundleRoot 'OpenCode Browser Engine' -InputArchive "$in\unsigned-browser-cef-windows-$a.zip" -StageDir "$env:RUNNER_TEMP\work\cef-$a" -AllowPE @('libcef.dll','dxcompiler.dll') -AllowData $cefData -AllowLocales
    }
    if ($env:BROWSER_ENGINE -eq 'true') {
      & $PSCommandPath -Mode Unpack -Arch $a -BundleRoot 'OpenCode Browser Engine' -InputArchive "$in\unsigned-browser-wrapper-windows-$a.zip" -StageDir "$env:RUNNER_TEMP\work\wrapper-$a" -AllowPE @('opencode-browser-engine.exe','chrome_elf.dll','opencode-browser-engine.dll') -RequireMinStackExe 'opencode-browser-engine.exe'
      if ($env:BROWSER_CEF -ne 'true') {
        $cefTar = "$env:RUNNER_TEMP\live-cef-$a.tar.zst"; $cDir = "$env:RUNNER_TEMP\combined\$a"
        $bash = if (Test-Path 'C:\Program Files\Git\bin\bash.exe') { 'C:\Program Files\Git\bin\bash.exe' } else { 'bash' }
        & $bash (Join-Path $PSScriptRoot 'engine-feed.sh').Replace('\', '/') --resolve-cef "windows-$a-cef" --cef-version "$env:CEF_VERSION" --download "$cefTar" > $null
        if ($LASTEXITCODE -ne 0) { throw "Failed to resolve windows-$a-cef" }
        if (Test-Path -LiteralPath $cDir) { Remove-Item -Recurse -Force -LiteralPath $cDir }
        New-Item -ItemType Directory -Force -Path $cDir | Out-Null
        & "$env:SystemRoot\System32\tar.exe" -xf $cefTar -C $cDir
        if ($LASTEXITCODE -ne 0) { throw "Failed to unpack live windows-$a-cef" }
      }
    }
    if ($env:OFFICE_ENGINE -eq 'true') {
      & $PSCommandPath -Mode Unpack -Arch $a -BundleRoot 'OpenCode Office Engine' -InputArchive "$in\unsigned-office-windows-$a.zip" -StageDir "$env:RUNNER_TEMP\work\office-$a" -AllowPE @('opencode-office-engine.exe')
    }
  }
  return
}
if ($Mode -eq 'PackEngines') {
  $out = Join-Path $env:RUNNER_TEMP 'out'
  foreach ($a in 'x64', 'arm64') {
    if ($env:BROWSER_CEF -eq 'true') {
      & $PSCommandPath -Mode Pack -BundleRoot 'OpenCode Browser Engine' -StageDir "$env:RUNNER_TEMP\work\cef-$a" -OutTarZst "$out\OpenCode-Browser-CEF-$env:CEF_VERSION-windows-$a.tar.zst"
    }
    if ($env:BROWSER_ENGINE -eq 'true') {
      & $PSCommandPath -Mode Pack -BundleRoot 'OpenCode Browser Engine' -StageDir "$env:RUNNER_TEMP\work\wrapper-$a" -OutTarZst "$out\OpenCode-Browser-Engine-Wrapper-$env:BROWSER_VERSION-windows-$a.tar.zst"
      $cDir = "$env:RUNNER_TEMP\combined\$a"
      if ($env:BROWSER_CEF -eq 'true') {
        if (Test-Path -LiteralPath $cDir) { Remove-Item -Recurse -Force -LiteralPath $cDir }
        Copy-Item -Recurse -Force "$env:RUNNER_TEMP\work\cef-$a" $cDir
      }
      & $PSCommandPath -Mode Pack -BundleRoot 'OpenCode Browser Engine' -StageDir $cDir -OverlayFrom "$env:RUNNER_TEMP\work\wrapper-$a\OpenCode Browser Engine" -OutTarZst "$out\OpenCode-Browser-Engine-$env:BROWSER_VERSION-windows-$a.tar.zst"
    }
    if ($env:OFFICE_ENGINE -eq 'true') {
      & $PSCommandPath -Mode Pack -BundleRoot 'OpenCode Office Engine' -StageDir "$env:RUNNER_TEMP\work\office-$a" -OutTarZst "$out\OpenCode-Office-Engine-$env:OFFICE_VERSION-windows-$a.tar.zst"
    }
  }
  return
}

if ($Mode -eq 'UnpackDesktop') {
  $cliVer = $env:OPENCODE_VERSION
  if ($cliVer -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?\z') { throw "Invalid OPENCODE_VERSION: '$cliVer'" }
  $data = @('notification-icon.png','LICENSE','THIRD_PARTY_NOTICES.md')
  $tarExe = Join-Path $env:SystemRoot 'System32\tar.exe'
  foreach ($a in 'x64', 'arm64') {
    $stage = Join-Path $env:RUNNER_TEMP "work\desktop-$a"
    $optionalPE = @('blood_p2p.dll','libblood_p2p.dll')
    if ($a -eq 'x64') { $optionalPE += 'opencode-link.exe' }
    & $PSCommandPath -Mode Unpack -Arch $a -BundleRoot '.' `
      -InputArchive (Join-Path $env:RUNNER_TEMP "in\build-desktop-windows-$a\unsigned-desktop-windows-$a.zip") `
      -StageDir $stage -AllowPE @('opencode-desktop.exe','opencode-desktop.dll') -OptionalPE $optionalPE `
      -RequireMinStackExe 'opencode-desktop.exe' -AllowData $data -AllowI18n
    $cliTarget = if ($a -eq 'x64') { 'x64-baseline' } else { 'arm64' }
    $tgz = Join-Path $env:RUNNER_TEMP "in\build-npm-windows\opencode-cli-windows-$cliTarget-$cliVer.tgz"
    if (-not (Test-Path -LiteralPath $tgz -PathType Leaf)) { throw "Missing CLI tarball: $tgz" }
    $entries = @(& $tarExe -tzf $tgz | Where-Object { $_ })
    if ($LASTEXITCODE -ne 0 -or $entries.Count -eq 0) { throw "Failed to list CLI tarball: $tgz" }
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $found = $false
    foreach ($e in $entries) {
      $n = $e.TrimEnd('/')
      if ($e.StartsWith('/') -or $e.Contains('\') -or $e.Contains(':') -or ($n.Split('/') -contains '..') -or -not $seen.Add($n)) {
        throw "Unsafe or duplicate tar entry in ${tgz}: $e"
      }
      if ($n -ceq 'package/bin/opencode.exe') { $found = $true }
    }
    if (-not $found) { throw "Missing package/bin/opencode.exe in $tgz" }
    $psi = [Diagnostics.ProcessStartInfo]::new($tarExe)
    $psi.UseShellExecute = $false; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    foreach ($arg in '--fast-read', '-xzOf', $tgz, 'package/bin/opencode.exe') { [void]$psi.ArgumentList.Add($arg) }
    $proc = [Diagnostics.Process]::Start($psi); $ms = [IO.MemoryStream]::new()
    try {
      $errTask = $proc.StandardError.ReadToEndAsync(); $proc.StandardOutput.BaseStream.CopyTo($ms); $proc.WaitForExit()
      if ($proc.ExitCode -ne 0) { throw "Failed to stream opencode.exe from ${tgz}: $($errTask.GetAwaiter().GetResult())" }
      $b = $ms.ToArray()
    } finally { $ms.Dispose(); $proc.Dispose() }
    $off = if ($b.Length -ge 0x100) { [BitConverter]::ToInt32($b, 0x3C) } else { -1 }
    $expectedMachine = if ($a -eq 'arm64') { [uint16]0xAA64 } else { [uint16]0x8664 }
    if ($off -lt 0 -or ($off + 104) -gt $b.Length -or [BitConverter]::ToUInt32($b, $off) -ne 0x00004550 -or
        [BitConverter]::ToUInt16($b, $off + 4) -ne $expectedMachine -or [BitConverter]::ToUInt16($b, $off + 24) -ne 0x20B) {
      throw "Invalid or wrong-arch injected CLI PE for $a in $tgz"
    }
    [IO.File]::WriteAllBytes((Join-Path $stage 'opencode-cli.exe'), $b)
    [IO.File]::WriteAllText((Join-Path $stage 'opencode-cli.version'), "$cliVer`n", [Text.UTF8Encoding]::new($false))
  }
  return
}
if ($Mode -eq 'PackDesktop') {
  foreach ($a in 'x64', 'arm64') {
    & $PSCommandPath -Mode Pack -BundleRoot '.' -StageDir (Join-Path $env:RUNNER_TEMP "work\desktop-$a") `
      -OutTarZst "$env:RUNNER_TEMP\out-zst-$a\opencode-desktop-win-$a.tar.zst" `
      -OutZip "$env:RUNNER_TEMP\out-zip\opencode-desktop-win-$a.zip"
  }
  return
}
if ($Mode -eq 'StageSetup') {
  $work = Join-Path $env:RUNNER_TEMP 'work'
  if (Test-Path -LiteralPath $work) { Remove-Item -Recurse -Force -LiteralPath $work }
  New-Item -ItemType Directory -Force -Path $work | Out-Null
  foreach ($a in 'x64', 'arm64') {
    $src = Join-Path $env:RUNNER_TEMP "in\pack-desktop-windows-$a\opencode-desktop-win-$a.exe"
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { throw "Missing setup executable: $src" }
    $b = [IO.File]::ReadAllBytes($src)
    if ($b.Length -lt 0x100) { throw "Truncated setup PE: $src" }
    $off = [BitConverter]::ToInt32($b, 0x3C)
    if ($off -lt 0 -or ($off + 104) -gt $b.Length -or [BitConverter]::ToUInt32($b, $off) -ne 0x00004550) { throw "Invalid PE header: $src" }
    $expectedMachine = if ($a -eq 'arm64') { [uint16]0xAA64 } else { [uint16]0x8664 }
    $machine = [BitConverter]::ToUInt16($b, $off + 4)
    $optMagic = [BitConverter]::ToUInt16($b, $off + 24)
    if ($machine -ne $expectedMachine -or $optMagic -ne 0x20B) { throw "Setup PE arch/magic mismatch for $a (machine=0x$($machine.ToString('x4')) magic=0x$($optMagic.ToString('x')))" }
    Copy-Item -LiteralPath $src -Destination (Join-Path $work "opencode-desktop-win-$a.exe") -Force
  }
  Write-Output 'ok - staged Windows desktop setups (x64, arm64)'
  return
}
if ($Mode -eq 'PackSetup') {
  $work = Join-Path $env:RUNNER_TEMP 'work'
  $out = Join-Path $env:RUNNER_TEMP 'out'
  & $PSCommandPath -Mode Pack -BundleRoot '.' -StageDir $work
  New-Item -ItemType Directory -Force -Path $out | Out-Null
  foreach ($a in 'x64', 'arm64') {
    $src = Join-Path $work "opencode-desktop-win-$a.exe"
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { throw "Missing signed setup: $src" }
    Copy-Item -LiteralPath $src -Destination (Join-Path $out "opencode-desktop-win-$a.exe") -Force
  }
  Write-Output 'ok - verified and packed Windows desktop setups (x64, arm64)'
  return
}

if ($Mode -eq 'Unpack') {
  if (-not $InputArchive -or -not (Test-Path -LiteralPath $InputArchive)) { throw "Missing -InputArchive '$InputArchive'." }
  if (-not $Arch) { throw '-Arch (x64 or arm64) is required for -Mode Unpack.' }
  $zip = [IO.Compression.ZipFile]::OpenRead($InputArchive)
  try {
    if ($zip.Entries.Count -eq 0) { throw "Empty zip archive: $InputArchive" }
    foreach ($entry in $zip.Entries) {
      $raw = $entry.FullName
      if ($raw.StartsWith('/') -or $raw.StartsWith('\') -or $raw.Contains('\') -or $raw.Contains(':')) {
        throw "Refusing unsafe zip path: $raw"
      }
      $norm = $raw.TrimEnd('/')
      $segs = $norm.Split('/')
      if (($segs -contains '') -or ($segs -contains '.') -or ($segs -contains '..')) {
        throw "Refusing unsafe zip path segment: $raw"
      }
      $modeBits = ($entry.ExternalAttributes -shr 16) -band 0xF000
      if ($modeBits -notin @(0, 0x8000, 0x4000)) { throw "Refusing non-regular zip entry (0x$($modeBits.ToString('x'))): $raw" }
      if ($BundleRoot -ne '.' -and $norm -ne $BundleRoot -and -not $norm.StartsWith("$BundleRoot/")) {
        throw "Refusing zip entry outside '$BundleRoot': $raw"
      }
    }
  } finally { $zip.Dispose() }

  if (Test-Path -LiteralPath $StageDir) { Remove-Item -Recurse -Force -LiteralPath $StageDir }
  New-Item -ItemType Directory -Force -Path $StageDir | Out-Null
  [IO.Compression.ZipFile]::ExtractToDirectory($InputArchive, $StageDir)
  $root = if ($BundleRoot -eq '.') { $StageDir } else {
    $top = @(Get-ChildItem -LiteralPath $StageDir -Force)
    if ($top.Count -ne 1 -or $top[0].Name -ne $BundleRoot -or -not $top[0].PSIsContainer) {
      throw "Expected single top-level directory '$BundleRoot' in $StageDir."
    }
    $top[0].FullName
  }
  Assert-NoReparse $root

  $expectedMachine = if ($Arch -eq 'arm64') { [uint16]0xAA64 } else { [uint16]0x8664 }
  $peFiles = @()
  foreach ($f in @(Get-ChildItem -LiteralPath $root -Recurse -File -Force)) {
    $rel = $f.FullName.Substring($root.Length + 1).Replace('\', '/')
    if ($rel -match '\.(exe|dll)$') {
      $peFiles += $rel
      $b = [IO.File]::ReadAllBytes($f.FullName)
      if ($b.Length -lt 0x100) { throw "Truncated PE image: $rel" }
      $off = [BitConverter]::ToInt32($b, 0x3C)
      if ($off -lt 0 -or ($off + 104) -gt $b.Length -or [BitConverter]::ToUInt32($b, $off) -ne 0x00004550) {
        throw "Invalid PE header: $rel"
      }
      $machine = [BitConverter]::ToUInt16($b, $off + 4)
      $optMagic = [BitConverter]::ToUInt16($b, $off + 24)
      if ($machine -ne $expectedMachine -or $optMagic -ne 0x20B) {
        throw "$rel PE arch/magic mismatch (machine=0x$($machine.ToString('x4')) magic=0x$($optMagic.ToString('x')))"
      }
      if ($RequireMinStackExe -and $rel -eq $RequireMinStackExe) {
        $stack = [BitConverter]::ToUInt64($b, $off + 24 + 72)
        if ($stack -lt 8388608) { throw "$rel SizeOfStackReserve=$stack (< 8 MiB required)" }
      }
    } elseif ($AllowAnyData -or ($AllowData -contains $rel) -or ($AllowLocales -and $rel -match '^locales/[A-Za-z0-9_-]+\.pak$') -or ($AllowI18n -and $rel -match '^i18n/[A-Za-z0-9_-]+\.(txt|spans)$')) {
      continue
    } else {
      throw "Unexpected non-PE file in $BundleRoot`: $rel"
    }
  }
  $sortedPE = @($peFiles | Sort-Object)
  $presentOptionalPE = @($OptionalPE | Where-Object { $sortedPE -contains $_ })
  $expectedPE = @($AllowPE + $presentOptionalPE | Sort-Object -Unique)
  if (($sortedPE -join "`n") -ne ($expectedPE -join "`n")) {
    throw "PE allowlist mismatch in $BundleRoot. Expected: [$($expectedPE -join ', ')]. Found: [$($sortedPE -join ', ')]."
  }
  Write-Output "ok - unpacked $BundleRoot ($Arch; $($sortedPE.Count) PEs verified)"
  return
}

$root = if ($BundleRoot -eq '.') { $StageDir } else { Join-Path $StageDir $BundleRoot }
if (-not (Test-Path -LiteralPath $root -PathType Container)) { throw "Missing stage bundle directory: $root" }
Assert-NoReparse $root
if ($OverlayFrom) {
  if (-not (Test-Path -LiteralPath $OverlayFrom -PathType Container)) { throw "Missing -OverlayFrom '$OverlayFrom'." }
  foreach ($f in @(Get-ChildItem -LiteralPath $OverlayFrom -File | Where-Object { $_.Name -match '\.(exe|dll)$' })) {
    Copy-Item -LiteralPath $f.FullName -Destination (Join-Path $root $f.Name) -Force
  }
}

if ($env:OPENCODE_DRY_RUN -ne 'true') {
  $pes = @(Get-ChildItem -LiteralPath $root -Recurse -File | Where-Object { $_.Name -match '\.(exe|dll)$' })
  if ($pes.Count -eq 0) { throw "No PE files found under $root to verify." }
  $thumbs = @{}
  foreach ($pe in $pes) {
    $sig = Get-AuthenticodeSignature -LiteralPath $pe.FullName
    if ($sig.Status -ne 'Valid') { throw "Invalid Authenticode signature on $($pe.FullName): $($sig.Status)" }
    if ($null -eq $sig.TimeStamperCertificate) { throw "Missing RFC 3161 timestamp on $($pe.FullName)" }
    $cn = $sig.SignerCertificate.GetNameInfo([Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false)
    if ($cn -notin @($Publisher, 'Anomaly Innovations, Inc')) { throw "Unexpected signer CN '$cn' on $($pe.FullName)" }
    if ($pe.Name -in @('opencode-browser-engine.exe', 'chrome_elf.dll', 'opencode-browser-engine.dll')) {
      $thumbs[$pe.Name] = $sig.SignerCertificate.Thumbprint
    }
  }
  if ($thumbs.Count -gt 0) {
    $unique = @($thumbs.Values | Sort-Object -Unique)
    if ($thumbs.Count -ne 3 -or $unique.Count -ne 1) {
      throw "CEF CheckDllCodeSigning leaf thumbprint mismatch across wrapper PEs: $($thumbs | ConvertTo-Json -Compress)"
    }
  }
}

if ($OutTarZst) {
  $tarExe = Join-Path $env:SystemRoot 'System32\tar.exe'
  $parent = Split-Path -Parent $OutTarZst
  if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
  if (Test-Path -LiteralPath $OutTarZst) { Remove-Item -Force -LiteralPath $OutTarZst }
  $rels = @(Get-ChildItem -LiteralPath $root -Recurse -File -Force | ForEach-Object { $_.FullName.Substring($root.Length + 1).Replace('\', '/') })
  $priority = @('libcef.dll', 'dxcompiler.dll')
  $ordered = @($priority | Where-Object { $rels -contains $_ }) + @($rels | Where-Object { $priority -notcontains $_ } | Sort-Object)
  [string[]]$entries = @(if ($BundleRoot -eq '.') { $ordered } else { $ordered | ForEach-Object { "$BundleRoot/$_" } })
  if ($entries.Count -eq 0) { throw "No files found under $root to pack" }
  $zstLevel = if ($env:OPENCODE_CHANNEL -eq 'latest') { 19 } else { 3 }
  & $tarExe --format ustar --zstd --options "zstd:compression-level=$zstLevel,zstd:threads=0" -cf $OutTarZst -C $StageDir @entries
  if ($LASTEXITCODE -ne 0) { throw "tar failed creating $OutTarZst" }
  Write-Output "ok - packed $OutTarZst ($(Get-Item -LiteralPath $OutTarZst | ForEach-Object Length) bytes)"
}
if ($OutZip) {
  $parent = Split-Path -Parent $OutZip
  if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
  if (Test-Path -LiteralPath $OutZip) { Remove-Item -Force -LiteralPath $OutZip }
  $zipLevel = if ($env:OPENCODE_CHANNEL -eq 'latest') { [IO.Compression.CompressionLevel]::Optimal } else { [IO.Compression.CompressionLevel]::Fastest }
  [IO.Compression.ZipFile]::CreateFromDirectory($StageDir, $OutZip, $zipLevel, $false)
  Write-Output "ok - packed $OutZip ($(Get-Item -LiteralPath $OutZip | ForEach-Object Length) bytes)"
}