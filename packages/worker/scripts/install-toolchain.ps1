#requires -Version 5.1
# Installs the pinned Blood compiler from the public anomalyco/blood release
# (see scripts/blood-rev), verifies its SHA-256 digest, and fetches the locked
# first-party packages declared in package.lock.
#
# Usage:
#   $bloodDir = & .\scripts\install-toolchain.ps1
#   Prints the directory holding blood.exe on stdout; diagnostics go to stderr.
[CmdletBinding()]
param(
    [string]$ToolchainDir = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Ensure TLS 1.2 is enabled on Windows PowerShell 5.1 without disabling TLS 1.3.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

function Write-ErrLine {
    param([string]$Message)
    [Console]::Error.WriteLine($Message)
}

function Read-BloodRev {
    param([string]$Path)
    $map = @{}
    foreach ($raw in [System.IO.File]::ReadAllLines($Path)) {
        $line = $raw.Trim()
        if ($line.Length -eq 0 -or $line.StartsWith('#')) { continue }
        $eq = $line.IndexOf('=')
        if ($eq -le 0) { continue }
        $k = $line.Substring(0, $eq).Trim()
        $v = $line.Substring($eq + 1).Trim()
        $map[$k] = $v
    }
    return $map
}

function Find-BloodExe {
    param([string]$Dir)
    $binPath = Join-Path (Join-Path $Dir 'bin') 'blood.exe'
    if (Test-Path -LiteralPath $binPath) { return $binPath }
    $rootPath = Join-Path $Dir 'blood.exe'
    if (Test-Path -LiteralPath $rootPath) { return $rootPath }
    $found = Get-ChildItem -LiteralPath $Dir -Recurse -File -Filter 'blood.exe' | Select-Object -First 1
    if ($null -ne $found) { return $found.FullName }
    return ''
}

$arch = if (-not [string]::IsNullOrWhiteSpace($env:PROCESSOR_ARCHITEW6432)) {
    $env:PROCESSOR_ARCHITEW6432
} else {
    $env:PROCESSOR_ARCHITECTURE
}
if ($arch -ne 'AMD64') {
    throw "error: no Blood toolchain for Windows-$arch (only windows-x86_64 is supported)"
}

$RootDir = [System.IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot))
$RevPath = Join-Path $PSScriptRoot 'blood-rev'
$Rev = Read-BloodRev -Path $RevPath

$BloodRepo = if ($Rev.ContainsKey('BLOOD_REPO')) { $Rev['BLOOD_REPO'] } else { '' }
$BloodTag = if ($Rev.ContainsKey('BLOOD_TAG')) { $Rev['BLOOD_TAG'] } else { '' }
$ExpectedSha = if ($Rev.ContainsKey('TOOLCHAIN_WINDOWS_X86_64_SHA256')) { $Rev['TOOLCHAIN_WINDOWS_X86_64_SHA256'] } else { '' }
if ([string]::IsNullOrWhiteSpace($BloodRepo) -or
    [string]::IsNullOrWhiteSpace($BloodTag) -or
    [string]::IsNullOrWhiteSpace($ExpectedSha)) {
    throw 'error: missing BLOOD_REPO, BLOOD_TAG, or TOOLCHAIN_WINDOWS_X86_64_SHA256 in scripts/blood-rev'
}

$Platform = 'windows-x86_64'
$BloodVer = $BloodTag.TrimStart('v')
$Compiler = "blood-$BloodVer-$Platform.zip"
$Url = "https://github.com/$BloodRepo/releases/download/$BloodTag/$Compiler"

if ([string]::IsNullOrWhiteSpace($ToolchainDir)) {
    $baseDir = if (-not [string]::IsNullOrWhiteSpace($env:RUNNER_TEMP)) {
        $env:RUNNER_TEMP
    } else {
        Join-Path $RootDir '.build'
    }
    $Dest = Join-Path (Join-Path $baseDir 'blood-toolchain') "$BloodTag-$Platform"
} else {
    $Dest = $ToolchainDir
}
$Dest = [System.IO.Path]::GetFullPath($Dest)

$TempBase = if (-not [string]::IsNullOrWhiteSpace($env:RUNNER_TEMP)) {
    $env:RUNNER_TEMP
} else {
    [System.IO.Path]::GetTempPath()
}
$Stage = Join-Path $TempBase ('blood-tc-' + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $Stage | Out-Null

try {
    $ZipPath = Join-Path $Stage $Compiler
    $downloaded = $false
    $prevProg = $ProgressPreference
    try {
        $ProgressPreference = 'SilentlyContinue'
        for ($attempt = 1; $attempt -le 3; $attempt++) {
            try {
                Write-ErrLine "downloading $Url (attempt $attempt/3)"
                Invoke-WebRequest -Uri $Url -OutFile $ZipPath -UseBasicParsing
                $downloaded = $true
                break
            } catch {
                if ($attempt -eq 3) { throw }
                Start-Sleep -Seconds 2
            }
        }
    } finally {
        $ProgressPreference = $prevProg
    }
    if (-not $downloaded) {
        throw "error: failed to download $Url"
    }

    $actualSha = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $wantSha = $ExpectedSha.Trim().ToLowerInvariant()
    if ($actualSha -ne $wantSha) {
        throw "error: SHA-256 mismatch for $Compiler (got $actualSha, expected $wantSha)"
    }

    $ExtractDir = Join-Path $Stage 'extract'
    New-Item -ItemType Directory -Force -Path $ExtractDir | Out-Null
    Expand-Archive -LiteralPath $ZipPath -DestinationPath $ExtractDir -Force

    if (Test-Path -LiteralPath $Dest) {
        Get-ChildItem -LiteralPath $Dest -Recurse -Force -ErrorAction SilentlyContinue | ForEach-Object {
            if ($_.Attributes -band [System.IO.FileAttributes]::ReadOnly) {
                $_.Attributes = $_.Attributes -bxor [System.IO.FileAttributes]::ReadOnly
            }
        }
        Remove-Item -LiteralPath $Dest -Recurse -Force
    }
    $parentDest = Split-Path -Parent $Dest
    New-Item -ItemType Directory -Force -Path $parentDest | Out-Null
    Move-Item -LiteralPath $ExtractDir -Destination $Dest
} finally {
    if (Test-Path -LiteralPath $Stage) {
        Remove-Item -LiteralPath $Stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$BloodBin = Find-BloodExe -Dir $Dest
if ([string]::IsNullOrWhiteSpace($BloodBin)) {
    throw "error: blood.exe not found in $Compiler"
}

Push-Location -LiteralPath $RootDir
try {
    $prevEap = $ErrorActionPreference
    $global:LASTEXITCODE = 0
    try {
        $ErrorActionPreference = 'Continue'
        $fetchOut = @(& $BloodBin '--no-color' 'pkg' 'fetch' 2>&1)
        $rc = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevEap
    }
    foreach ($line in $fetchOut) {
        Write-ErrLine ([string]$line)
    }
    if ($null -eq $rc -or $rc -ne 0) {
        throw "error: blood pkg fetch failed with exit code $rc"
    }
} finally {
    Pop-Location
}

Write-ErrLine "installed Blood $BloodTag ($Platform) from $BloodRepo and fetched package.lock deps"
Write-Output (Split-Path -Parent $BloodBin)
