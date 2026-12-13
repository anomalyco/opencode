# Checks the Authenticode signatures CI applied through Azure Artifact Signing: every program
# and library under the given folders, and in the zips and tar.zst archives there, must be
# validly signed and timestamped. With -Publisher, each must also be signed by one of the
# approved certificate subjects (CERT_NAME_SIMPLE_DISPLAY_TYPE, the CN), synchronized with
# packages/desktop/crates/authenticode/src/lib.rs (LEGACY_PUBLISHER and CLEAN_PUBLISHER).
#
#   .github/release/verify-windows-authenticode.ps1 -Folders <folder>... [-Publisher <name>...]
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string[]] $Folders,
    [string[]] $Publisher = @()
)
$ErrorActionPreference = 'Stop'

if ($env:OPENCODE_DRY_RUN -eq 'true') {
    Write-Output 'dry-run: skipping Authenticode signature checks'
    return
}

# Approved Anomaly Innovations CNs matching packages/desktop/crates/authenticode/src/lib.rs.
$AnomalyPublishers = @(
    'Anomaly Innovations, Inc https://anoma.ly/',
    'Anomaly Innovations, Inc'
)
$allowedPublishers = @()
foreach ($p in $Publisher) {
    if (-not $p) { continue }
    if ($AnomalyPublishers -contains $p) {
        foreach ($ap in $AnomalyPublishers) {
            if ($allowedPublishers -notcontains $ap) { $allowedPublishers += $ap }
        }
    } elseif ($allowedPublishers -notcontains $p) {
        $allowedPublishers += $p
    }
}

$roots = @($Folders | ForEach-Object { (Resolve-Path -LiteralPath $_).Path })
foreach ($zip in @($roots | ForEach-Object { Get-ChildItem -LiteralPath $_ -Recurse -File -Filter *.zip })) {
    $into = Join-Path ([IO.Path]::GetTempPath()) "verify-$($zip.BaseName)-$([guid]::NewGuid())"
    Expand-Archive -LiteralPath $zip.FullName -DestinationPath $into
    $roots += $into
}
$tarExe = Join-Path $env:SystemRoot 'System32\tar.exe'
foreach ($zst in @($roots | ForEach-Object { Get-ChildItem -LiteralPath $_ -Recurse -File -Filter *.tar.zst })) {
    $into = Join-Path ([IO.Path]::GetTempPath()) "verify-$($zst.BaseName)-$([guid]::NewGuid())"
    New-Item -ItemType Directory -Force -Path $into | Out-Null
    & $tarExe -xf $zst.FullName -C $into
    if ($LASTEXITCODE -ne 0) { throw "Could not unpack $($zst.FullName)." }
    $roots += $into
}
$files = @($roots | ForEach-Object { Get-ChildItem -LiteralPath $_ -Recurse -File | Where-Object Extension -in '.exe', '.dll' })
if ($files.Count -eq 0) { throw "No programs or libraries in $($Folders -join ', ')." }
foreach ($file in $files) {
    $signature = Get-AuthenticodeSignature -LiteralPath $file.FullName
    if ($signature.Status -ne 'Valid') {
        throw "$($file.FullName) is not validly signed: $($signature.Status) $($signature.StatusMessage)"
    }
    # Artifact Signing certificates last days; only the timestamp keeps the signature valid afterwards.
    if (-not $signature.TimeStamperCertificate) { throw "$($file.FullName) has no RFC 3161 timestamp." }
    $name = $signature.SignerCertificate.GetNameInfo([Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false)
    if ($allowedPublishers.Count -gt 0 -and ($allowedPublishers -cnotcontains $name)) {
        throw "$($file.FullName) is signed by '$name', expected one of: $($allowedPublishers -join ', ')."
    }
    Write-Output "ok - $($file.FullName) signed by $name"
}
Write-Output "verified $($files.Count) signatures"
