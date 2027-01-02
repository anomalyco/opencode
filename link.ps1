#requires -Version 5.1
# OpenCode Link one-step installer for Windows x64 (https://opencode.ai/link/install.ps1)
#
# Usage:
#   irm https://opencode.ai/link/install.ps1 | iex
#   & ([scriptblock]::Create((irm https://opencode.ai/link/install.ps1))) <code>
#   & ([scriptblock]::Create((irm https://opencode.ai/link/install.ps1))) --server https://... <code>
#   & ([scriptblock]::Create((irm https://opencode.ai/link/install.ps1))) join [flags] <code>
#
# Environment variables:
#   OPENCODE_LINK_VERSION / VERSION     Install a specific version (e.g. 0.2.0)
#   CHANNEL                             Release channel: latest (default) or dev
#   OPENCODE_LINK_INSTALL_DIR           Install directory (default: %LOCALAPPDATA%\opencode-link\bin)
#   NO_COLOR                            Disable colored status messages when set

function Install-OpenCodeLink {
    param(
        [string[]]$CliArgs = @()
    )

    Set-StrictMode -Version Latest
    $ErrorActionPreference = 'Stop'

    # Ensure TLS 1.2 is enabled on Windows PowerShell 5.1 without disabling TLS 1.3.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $useColor = [string]::IsNullOrEmpty($env:NO_COLOR)

    function Write-Info {
        param([string]$Message)
        if ($useColor) {
            Write-Host $Message -ForegroundColor DarkGray
        } else {
            Write-Host $Message
        }
    }

    function Fail-Install {
        param([string]$Message)
        if ($useColor) {
            Write-Host "Error: $Message" -ForegroundColor Red
        } else {
            Write-Host "Error: $Message"
        }
        throw "opencode-link installer: $Message"
    }

    function Test-ValidSha256 {
        param([string]$Value)
        return (-not [string]::IsNullOrEmpty($Value)) -and ($Value -cmatch '^[0-9a-f]{64}$')
    }

    function Test-ValidSize {
        param([string]$Value)
        if ([string]::IsNullOrEmpty($Value) -or ($Value -notmatch '^[1-9][0-9]*$')) {
            return $false
        }
        $parsed = [int64]0
        return [int64]::TryParse($Value, [ref]$parsed) -and ($parsed -gt 0)
    }

    function Get-PropValue {
        param($Object, [string]$Name)
        if ($null -eq $Object) { return $null }
        $prop = $Object.PSObject.Properties[$Name]
        if ($null -eq $prop) { return $null }
        return $prop.Value
    }

    # HTTPS-only GET that rejects non-HTTPS initial URLs and non-HTTPS redirects.
    function Invoke-HttpsGet {
        param(
            [string]$Url,
            [string]$Accept = '',
            [string]$OutFile = '',
            [int]$TimeoutMs = 15000
        )
        $current = $null
        if (-not [System.Uri]::TryCreate($Url, [System.UriKind]::Absolute, [ref]$current)) {
            throw "Invalid URL: $Url"
        }
        for ($hops = 0; $hops -le 10; $hops++) {
            if ($current.Scheme -ne 'https') {
                throw "Refusing non-HTTPS URL: $current"
            }
            $req = [System.Net.WebRequest]::CreateHttp($current)
            $req.Method = 'GET'
            $req.AllowAutoRedirect = $false
            $req.UserAgent = 'opencode-link-installer'
            $req.Timeout = $TimeoutMs
            $req.ReadWriteTimeout = $TimeoutMs
            if (-not [string]::IsNullOrEmpty($Accept)) {
                $req.Accept = $Accept
            }
            $resp = $null
            try {
                $resp = [System.Net.HttpWebResponse]$req.GetResponse()
                $code = [int]$resp.StatusCode
                if ($code -in @(301, 302, 303, 307, 308)) {
                    $loc = $resp.Headers['Location']
                    if ([string]::IsNullOrWhiteSpace($loc)) {
                        throw "Redirect ($code) missing Location header from $current"
                    }
                    $next = $null
                    if (-not [System.Uri]::TryCreate($current, $loc, [ref]$next)) {
                        throw "Invalid redirect Location '$loc' from $current"
                    }
                    if ($next.Scheme -ne 'https') {
                        throw "Refusing non-HTTPS redirect to: $next"
                    }
                    $current = $next
                    continue
                }
                if ($code -lt 200 -or $code -ge 300) {
                    throw "HTTP $code from $current"
                }
                $stream = $resp.GetResponseStream()
                try {
                    if (-not [string]::IsNullOrEmpty($OutFile)) {
                        $fs = [System.IO.File]::Open($OutFile, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write, [System.IO.FileShare]::None)
                        try {
                            $stream.CopyTo($fs)
                        } finally {
                            $fs.Dispose()
                        }
                        return $null
                    }
                    $reader = New-Object System.IO.StreamReader($stream, [System.Text.Encoding]::UTF8)
                    try {
                        return $reader.ReadToEnd()
                    } finally {
                        $reader.Dispose()
                    }
                } finally {
                    if ($null -ne $stream) { $stream.Dispose() }
                }
            } finally {
                if ($null -ne $resp) { $resp.Dispose() }
            }
        }
        throw "Too many redirects fetching $Url"
    }

    function Try-FetchJson {
        param([string]$Url, [string]$Accept = '')
        try {
            $raw = Invoke-HttpsGet -Url $Url -Accept $Accept -TimeoutMs 15000
            if ([string]::IsNullOrWhiteSpace($raw)) { return $null }
            return ($raw | ConvertFrom-Json)
        } catch {
            return $null
        }
    }

    function Get-UpdateArtifactMeta {
        param($Doc, [string]$ArtifactName)
        $meta = Get-PropValue $Doc 'metadata'
        $files = Get-PropValue $meta 'files'
        if ($null -eq $files) {
            $files = Get-PropValue $Doc 'files'
        }
        $entry = Get-PropValue $files $ArtifactName
        if ($null -eq $entry) { return $null }
        $shaRaw = Get-PropValue $entry 'sha256'
        $sizeRaw = Get-PropValue $entry 'size'
        if ($null -eq $shaRaw -or $null -eq $sizeRaw) { return $null }
        $sha = ([string]$shaRaw).ToLowerInvariant()
        $sizeStr = [string]$sizeRaw
        if (-not (Test-ValidSha256 $sha) -or -not (Test-ValidSize $sizeStr)) { return $null }
        return @{ Sha256 = $sha; Size = [int64]$sizeStr }
    }

    function Get-GitHubReleaseArtifactMeta {
        param($Doc, [string]$ArtifactName)
        $assets = Get-PropValue $Doc 'assets'
        if ($null -eq $assets) { return $null }
        foreach ($asset in @($assets)) {
            $name = Get-PropValue $asset 'name'
            if ([string]$name -cne $ArtifactName) { continue }
            $digest = [string](Get-PropValue $asset 'digest')
            $sizeRaw = Get-PropValue $asset 'size'
            if ($null -eq $sizeRaw -or -not $digest.StartsWith('sha256:')) { return $null }
            $sha = $digest.Substring(7).ToLowerInvariant()
            $sizeStr = [string]$sizeRaw
            if (-not (Test-ValidSha256 $sha) -or -not (Test-ValidSize $sizeStr)) { return $null }
            return @{ Sha256 = $sha; Size = [int64]$sizeStr }
        }
        return $null
    }

    function Get-DefaultStateDir {
        if (-not [string]::IsNullOrWhiteSpace($env:XDG_STATE_HOME)) {
            return Join-Path $env:XDG_STATE_HOME 'opencode-link'
        }
        if (-not [string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
            return Join-Path $env:LOCALAPPDATA 'opencode-link'
        }
        if (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
            return Join-Path $env:USERPROFILE '.opencode-link'
        }
        return ''
    }

    $isWin = ($env:OS -eq 'Windows_NT') -or ([System.Environment]::OSVersion.Platform -eq [System.PlatformID]::Win32NT)
    if (-not $isWin) {
        Fail-Install 'This installer is for Windows. Use https://opencode.ai/link/install on Linux and macOS.'
    }

    $rawArch = if (-not [string]::IsNullOrWhiteSpace($env:PROCESSOR_ARCHITEW6432)) {
        $env:PROCESSOR_ARCHITEW6432
    } else {
        $env:PROCESSOR_ARCHITECTURE
    }
    switch ($rawArch.ToUpperInvariant()) {
        'AMD64' { $arch = 'x86_64' }
        'X64'   { $arch = 'x86_64' }
        'ARM64' { Fail-Install 'Windows ARM64 is not yet supported for opencode-link (only Windows x64 is available).' }
        default { Fail-Install "Unsupported Windows architecture: $rawArch" }
    }

    $stateDir = Get-DefaultStateDir
    if (-not [string]::IsNullOrWhiteSpace($env:OPENCODE_LINK_INSTALL_DIR)) {
        $installDir = $env:OPENCODE_LINK_INSTALL_DIR
    } elseif (-not [string]::IsNullOrWhiteSpace($stateDir)) {
        $installDir = Join-Path $stateDir 'bin'
    } else {
        Fail-Install 'Cannot determine install directory; set OPENCODE_LINK_INSTALL_DIR.'
    }
    $installDir = [System.IO.Path]::GetFullPath($installDir)
    $binPath = Join-Path $installDir 'opencode-link.exe'
    $artifact = "opencode-link-windows-$arch.exe"

    $channel = if (-not [string]::IsNullOrWhiteSpace($env:CHANNEL)) { $env:CHANNEL.Trim().ToLowerInvariant() } else { 'latest' }
    if ($channel -cnotin @('latest', 'dev', 'beta', 'canary')) {
        Fail-Install "Invalid CHANNEL: $channel"
    }

    $metaDoc = $null
    $metaVersion = ''
    $requestedVersion = if (-not [string]::IsNullOrWhiteSpace($env:OPENCODE_LINK_VERSION)) {
        $env:OPENCODE_LINK_VERSION
    } elseif (-not [string]::IsNullOrWhiteSpace($env:VERSION)) {
        $env:VERSION
    } else {
        ''
    }

    if (-not [string]::IsNullOrEmpty($requestedVersion)) {
        $specificVersion = if ($requestedVersion.StartsWith('v')) { $requestedVersion.Substring(1) } else { $requestedVersion }
    } else {
        # Never send CLI arguments or pairing codes over HTTP.
        $metaDoc = Try-FetchJson -Url "https://opencode.ai/update/api/$channel/link/opencode"
        $mv = [string](Get-PropValue $metaDoc 'version')
        if ($mv.StartsWith('v')) { $mv = $mv.Substring(1) }
        $metaVersion = $mv
        $specificVersion = $metaVersion
        if ([string]::IsNullOrEmpty($specificVersion)) {
            Fail-Install "Failed to resolve opencode-link version from opencode.ai (channel: $channel)."
        }
    }

    # Match the release version grammar in .github/workflows/_build-worker.yml before building URLs.
    if ($specificVersion.Contains("`n") -or $specificVersion.Contains("`r") -or
        ($specificVersion -cnotmatch '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$')) {
        Fail-Install "Invalid opencode-link version: $specificVersion"
    }

    $needDownload = $true
    if (Test-Path -LiteralPath $binPath -PathType Leaf) {
        $prevEap = $ErrorActionPreference
        try {
            $ErrorActionPreference = 'Continue'
            $installedLines = @(& $binPath '--version' 2>$null)
            if ($LASTEXITCODE -eq 0 -and $installedLines.Count -gt 0) {
                $firstLine = ([string]$installedLines[0]).Trim()
                $parts = @($firstLine -split '\s+')
                if ($parts.Count -gt 0) {
                    $installedVer = $parts[$parts.Count - 1]
                    if ($installedVer.StartsWith('v')) { $installedVer = $installedVer.Substring(1) }
                    if ($installedVer -ceq $specificVersion) {
                        $needDownload = $false
                        Write-Info "opencode-link $specificVersion is already installed at $binPath."
                    }
                }
            }
        } catch {
            $needDownload = $true
        } finally {
            $ErrorActionPreference = $prevEap
        }
    }

    if ($needDownload) {
        if ($null -eq $metaDoc) {
            $metaDoc = Try-FetchJson -Url "https://opencode.ai/update/api/$channel/link/opencode"
            $mv = [string](Get-PropValue $metaDoc 'version')
            if ($mv.StartsWith('v')) { $mv = $mv.Substring(1) }
            $metaVersion = $mv
        }

        $expected = $null
        if ($null -ne $metaDoc -and $metaVersion -ceq $specificVersion) {
            $expected = Get-UpdateArtifactMeta -Doc $metaDoc -ArtifactName $artifact
        } elseif (-not [string]::IsNullOrEmpty($requestedVersion)) {
            # opencode.ai/update/api only exposes the active release per channel; fall back to the
            # immutable GitHub release metadata for older tagged versions.
            $ghDoc = Try-FetchJson -Url "https://api.github.com/repos/anomalyco/opencode/releases/tags/v$specificVersion" -Accept 'application/vnd.github+json'
            if ($null -ne $ghDoc) {
                $expected = Get-GitHubReleaseArtifactMeta -Doc $ghDoc -ArtifactName $artifact
            }
        }

        if ($null -eq $expected) {
            Fail-Install "Could not find published SHA-256 and size metadata for $artifact $specificVersion (refusing unverified install)."
        }

        New-Item -ItemType Directory -Force -Path $installDir | Out-Null
        $downloadUrl = "https://opencode.ai/files/bin/$specificVersion/$artifact"
        $tmpFile = Join-Path $installDir ('.opencode-link.tmp.' + [System.Guid]::NewGuid().ToString('N') + '.exe')
        $oldFile = "$binPath.old"

        try {
            Write-Info "Installing opencode-link $specificVersion (windows-$arch)..."
            try {
                Invoke-HttpsGet -Url $downloadUrl -OutFile $tmpFile -TimeoutMs 300000 | Out-Null
            } catch {
                Fail-Install "Failed to download $downloadUrl ($($_.Exception.Message))"
            }

            $actualSize = (Get-Item -LiteralPath $tmpFile).Length
            if ($actualSize -ne $expected.Size) {
                Fail-Install "Size mismatch for $artifact $specificVersion`: expected $($expected.Size) bytes, got $actualSize bytes."
            }

            $actualSha = (Get-FileHash -LiteralPath $tmpFile -Algorithm SHA256).Hash.ToLowerInvariant()
            if (-not (Test-ValidSha256 $actualSha) -or ($actualSha -cne $expected.Sha256)) {
                Fail-Install "SHA-256 mismatch for $artifact $specificVersion`: expected $($expected.Sha256), got $actualSha."
            }

            # Windows locks running executables against overwrite; rename any locked binary aside.
            if (Test-Path -LiteralPath $oldFile) {
                Remove-Item -LiteralPath $oldFile -Force -ErrorAction SilentlyContinue
            }
            $replaced = $false
            try {
                Move-Item -LiteralPath $tmpFile -Destination $binPath -Force
                $replaced = $true
            } catch {
                if (Test-Path -LiteralPath $binPath) {
                    Move-Item -LiteralPath $binPath -Destination $oldFile -Force
                    try {
                        Move-Item -LiteralPath $tmpFile -Destination $binPath -Force
                        $replaced = $true
                    } catch {
                        Move-Item -LiteralPath $oldFile -Destination $binPath -Force -ErrorAction SilentlyContinue
                        throw
                    }
                    Remove-Item -LiteralPath $oldFile -Force -ErrorAction SilentlyContinue
                } else {
                    throw
                }
            }
            if (-not $replaced) {
                Fail-Install "Failed to install $binPath."
            }
        } finally {
            if (Test-Path -LiteralPath $tmpFile) {
                Remove-Item -LiteralPath $tmpFile -Force -ErrorAction SilentlyContinue
            }
        }
    }

    $forward = @($CliArgs)
    $knownSingle = @('join', 'remove-server', 'run', 'serve', 'start', 'stop', 'status', 'install', 'uninstall', 'version', 'help', '-h', '--help', '-V', '--version')
    if ($forward.Count -eq 1 -and ($forward[0] -cnotin $knownSingle)) {
        $global:LASTEXITCODE = 0
        & $binPath 'join' '--install' '--' $forward[0]
        if ($LASTEXITCODE -ne 0) {
            Fail-Install "opencode-link exited with code $LASTEXITCODE."
        }
        return
    }

    if ($forward.Count -gt 0) {
        $isJoin = $false
        $prependJoin = $false
        $hasInstallFlag = $false
        $hasJoinFlag = $false
        $hasMetaFlag = $false
        $skipNext = $false
        $afterDoubleDash = $false
        $foundSubcmd = $false
        $otherSubcmds = @('remove-server', 'run', 'serve', 'start', 'stop', 'status', 'install', 'uninstall', 'version', 'help')
        $valueFlags = @('--state', '--name', '--stun', '--pub')
        $boolFlags = @('--json', '--reload', '--no-reload', '--no-udp')

        foreach ($arg in $forward) {
            if ($skipNext) {
                $skipNext = $false
                continue
            }
            if ($afterDoubleDash) {
                if (-not $foundSubcmd) {
                    $foundSubcmd = $true
                    $isJoin = $true
                    $prependJoin = $true
                }
                break
            }
            if ($arg -ceq '--') {
                $afterDoubleDash = $true
            } elseif ($arg -cin @('-h', '--help', '-V', '--version')) {
                $hasMetaFlag = $true
            } elseif ($arg -cin @('--install', '--no-install')) {
                $hasInstallFlag = $true
            } elseif ($arg -cin @('--server', '--relay')) {
                $hasJoinFlag = $true
                $skipNext = $true
            } elseif ($arg -cin $valueFlags) {
                $skipNext = $true
            } elseif ($arg -cin $boolFlags) {
                # Known boolean flag
            } elseif ($arg.StartsWith('-')) {
                # Unpadded 22-char base64url pairing tokens can start with '-' or '--'.
                if (-not $foundSubcmd -and ($arg -cmatch '^-[A-Za-z0-9_-]{21}$')) {
                    $foundSubcmd = $true
                    $isJoin = $true
                    $prependJoin = $true
                }
            } elseif (-not $foundSubcmd) {
                $foundSubcmd = $true
                if ($arg -ceq 'join') {
                    $isJoin = $true
                } elseif ($arg -cnotin $otherSubcmds) {
                    $isJoin = $true
                    $prependJoin = $true
                }
            }
        }

        if ($hasMetaFlag) {
            $isJoin = $false
            $prependJoin = $false
        } elseif (-not $foundSubcmd -and $hasJoinFlag) {
            $isJoin = $true
            $prependJoin = $true
        }
        if ($prependJoin) {
            if (-not $hasInstallFlag) {
                $forward = @('join', '--install') + $forward
            } else {
                $forward = @('join') + $forward
            }
        } elseif ($isJoin -and -not $hasInstallFlag) {
            $forward = @('--install') + $forward
        }

        $global:LASTEXITCODE = 0
        & $binPath @forward
        if ($LASTEXITCODE -ne 0) {
            Fail-Install "opencode-link exited with code $LASTEXITCODE."
        }
        return
    }

    Write-Info "Installed opencode-link $specificVersion to $binPath"

    $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $runEntry = Get-ItemProperty -LiteralPath $runKey -Name 'OpenCodeLink' -ErrorAction SilentlyContinue
    if ($null -ne $runEntry -and -not [string]::IsNullOrWhiteSpace($stateDir)) {
        $serviceBin = [System.IO.Path]::GetFullPath((Join-Path (Join-Path $stateDir 'bin') 'opencode-link.exe'))
        $samePath = $binPath.Equals($serviceBin, [System.StringComparison]::OrdinalIgnoreCase)
        $needsServiceUpdate = $needDownload
        if (-not $needsServiceUpdate -and -not $samePath) {
            if (-not (Test-Path -LiteralPath $serviceBin -PathType Leaf)) {
                $needsServiceUpdate = $true
            } else {
                $h1 = (Get-FileHash -LiteralPath $binPath -Algorithm SHA256).Hash
                $h2 = (Get-FileHash -LiteralPath $serviceBin -Algorithm SHA256).Hash
                if ($h1 -ne $h2) { $needsServiceUpdate = $true }
            }
        }
        if ($needsServiceUpdate) {
            Write-Info 'Updating installed opencode-link service...'
            $global:LASTEXITCODE = 0
            & $binPath 'install'
            if ($LASTEXITCODE -ne 0) {
                Fail-Install "opencode-link install exited with code $LASTEXITCODE."
            }
            $oldFile = "$binPath.old"
            if (Test-Path -LiteralPath $oldFile) {
                Remove-Item -LiteralPath $oldFile -Force -ErrorAction SilentlyContinue
            }
        }
    }

    $normInstall = $installDir.TrimEnd('\', '/')
    $inPath = $false
    foreach ($entry in @(($env:PATH -split ';'))) {
        if ([string]::IsNullOrWhiteSpace($entry)) { continue }
        if ($entry.Trim().TrimEnd('\', '/').Equals($normInstall, [System.StringComparison]::OrdinalIgnoreCase)) {
            $inPath = $true
            break
        }
    }
    if (-not $inPath) {
        Write-Info "Add $installDir to your PATH, or run:"
        Write-Host "  & `"$binPath`" join <code>"
    }
}

Install-OpenCodeLink -CliArgs @($args)
