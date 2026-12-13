# stage-desktop-windows.ps1: release-boundary validator and unpacker for Windows desktop
# signing jobs (sign-desktop-windows and sign-desktop-windows-setup). Enforces zip-slip
# checks, zero reparse points, and strict PE allowlists BEFORE Azure Artifact Signing runs.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('UnpackApp', 'StageSetups')][string]$Mode,
    [Parameter(Mandatory)][string]$InDir,
    [Parameter(Mandatory)][string]$WorkDir,
    [string[]]$Arches = @('x64', 'arm64')
)
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName System.IO.Compression.FileSystem

function Assert-NoReparsePoints([string]$Root) {
    $rootItem = Get-Item -LiteralPath $Root -Force
    if (($rootItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Refusing reparse point at root: $Root"
    }
    foreach ($item in @(Get-ChildItem -LiteralPath $Root -Recurse -Force)) {
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Refusing reparse point in signing workspace: $($item.FullName)"
        }
    }
}

function Assert-SafeZip([string]$ZipPath) {
    if (-not (Test-Path -LiteralPath $ZipPath -PathType Leaf)) {
        throw "Missing input zip: $ZipPath"
    }
    $zf = [IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        if ($zf.Entries.Count -eq 0) { throw "Empty zip archive: $ZipPath" }
        foreach ($entry in $zf.Entries) {
            $name = $entry.FullName
            if (-not $name) { throw "Empty entry name in $ZipPath" }
            $norm = $name.Replace('\', '/')
            if ($norm.StartsWith('/') -or $norm.Contains(':') -or ($norm.Split('/') -contains '..')) {
                throw "Refusing unsafe zip entry path '$name' in $ZipPath"
            }
            $mode = ($entry.ExternalAttributes -shr 16) -band 0xF000
            if ($mode -eq 0xA000) {
                throw "Refusing symlink entry '$name' in $ZipPath"
            }
        }
    } finally {
        $zf.Dispose()
    }
}

if (Test-Path -LiteralPath $WorkDir) {
    Remove-Item -Recurse -Force -LiteralPath $WorkDir
}
New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null

if ($Mode -eq 'UnpackApp') {
    $AllowedPE = @('opencode-desktop.exe', 'opencode-desktop.dll', 'opencode-cli.exe')
    foreach ($arch in $Arches) {
        $zip = Join-Path $InDir "build-desktop-windows-$arch/opencode-desktop-win-$arch.zip"
        Assert-SafeZip $zip
        $dest = Join-Path $WorkDir "windows-$arch"
        New-Item -ItemType Directory -Force -Path $dest | Out-Null
        Expand-Archive -LiteralPath $zip -DestinationPath $dest
        Assert-NoReparsePoints $dest

        $peFiles = @(
            Get-ChildItem -LiteralPath $dest -Recurse -File |
                Where-Object { $_.Extension -in '.exe', '.dll', '.node', '.msi', '.sys' } |
                ForEach-Object { $_.FullName.Substring($dest.Length + 1).Replace('\', '/') }
        )
        if ($peFiles -notcontains 'opencode-desktop.exe') {
            throw "windows-$arch bundle lacks required opencode-desktop.exe (found: $($peFiles -join ', '))"
        }
        foreach ($rel in $peFiles) {
            if ($AllowedPE -cnotcontains $rel) {
                throw "windows-$arch bundle contains unallowlisted executable/library '$rel' (allowed: $($AllowedPE -join ', '))"
            }
        }
        Write-Output "ok - staged windows-$arch desktop app ($($peFiles.Count) allowlisted PE files: $($peFiles -join ', '))"
    }
    return
}

if ($Mode -eq 'StageSetups') {
    $expectedSetups = @()
    foreach ($arch in $Arches) {
        $srcDir = Join-Path $InDir "setup-desktop-windows-$arch"
        Assert-NoReparsePoints $srcDir
        $fileName = "opencode-desktop-win-$arch.exe"
        $srcFile = Join-Path $srcDir $fileName
        if (-not (Test-Path -LiteralPath $srcFile -PathType Leaf)) {
            throw "Missing expected Windows setup installer: $srcFile"
        }
        $extraPe = @(
            Get-ChildItem -LiteralPath $srcDir -Recurse -File |
                Where-Object { $_.Extension -in '.exe', '.dll', '.node', '.msi', '.sys' } |
                ForEach-Object { $_.FullName.Substring($srcDir.Length + 1).Replace('\', '/') } |
                Where-Object { $_ -cne $fileName }
        )
        if ($extraPe.Count -gt 0) {
            throw "Unexpected extra executable/library in ${srcDir}: $($extraPe -join ', ')"
        }
        Copy-Item -LiteralPath $srcFile -Destination (Join-Path $WorkDir $fileName)
        $expectedSetups += $fileName
    }
    Assert-NoReparsePoints $WorkDir
    $stagedPe = @(Get-ChildItem -LiteralPath $WorkDir -Recurse -File | Where-Object { $_.Extension -in '.exe', '.dll' } | ForEach-Object Name | Sort-Object)
    $expectedSorted = @($expectedSetups | Sort-Object)
    if (($stagedPe -join "`n") -ne ($expectedSorted -join "`n")) {
        throw "Setup staging mismatch: expected [$($expectedSorted -join ', ')], found [$($stagedPe -join ', ')]"
    }
    Write-Output "ok - staged $($stagedPe.Count) Windows setup installers ($($stagedPe -join ', '))"
}
