<#
.SYNOPSIS
  Install OpenCode Custom Edition (younes372/opencode) into ~/.config/opencode and ~/.local/share/opencode.

.DESCRIPTION
  Deploys:
    - opencode.json (with secure environment variable references for all 17 providers)
    - cli.json & themes (Midnight Aurora)
    - persistent-memory plugin & bundled skills (learned-skill-capture, persistent-memory)
    - router proxy files (start-router.ps1, config.yaml, provider.json, master.key)
    - pre-populated user and project memory data & learned skills registry
.EXAMPLE
  pwsh install.ps1
#>
[CmdletBinding()]
param()

$ErrorActionPreference = "Stop"
$Source = Split-Path -Parent $MyInvocation.MyCommand.Path
$ConfigDir = if ($env:OPENCODE_CONFIG_DIR) { $env:OPENCODE_CONFIG_DIR } else { Join-Path $env:USERPROFILE ".config\opencode" }
$DataDir = if ($env:OPENCODE_MEMORY_DATA_DIR) { $env:OPENCODE_MEMORY_DATA_DIR } else { Join-Path $env:USERPROFILE ".local\share\opencode" }
$CustomDir = Join-Path $Source "custom"

Write-Host "=== Installing OpenCode Custom Edition (younes372) ===" -ForegroundColor Cyan

# 1. Config files
New-Item -ItemType Directory -Path (Join-Path $ConfigDir "themes") -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $ConfigDir "plugins\persistent-memory\lib") -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $ConfigDir "router") -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $DataDir "memory\projects") -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $DataDir "learned-skills") -Force | Out-Null

Copy-Item -LiteralPath (Join-Path $CustomDir "config\opencode.json") -Destination (Join-Path $ConfigDir "opencode.json") -Force
Copy-Item -LiteralPath (Join-Path $CustomDir "config\cli.json") -Destination (Join-Path $ConfigDir "cli.json") -Force
Copy-Item -LiteralPath (Join-Path $CustomDir "config\themes\midnight-aurora.json") -Destination (Join-Path $ConfigDir "themes\midnight-aurora.json") -Force

# 2. Persistent Memory Plugin & Skills
$PluginSrc = Join-Path $CustomDir "config\plugins\persistent-memory"
$PluginDest = Join-Path $ConfigDir "plugins\persistent-memory"
Copy-Item -LiteralPath (Join-Path $PluginSrc "index.ts") -Destination (Join-Path $PluginDest "index.ts") -Force
Copy-Item -Path (Join-Path $PluginSrc "lib\*.ts") -Destination (Join-Path $PluginDest "lib") -Force
@'
{
  "name": "opencode-persistent-memory",
  "version": "1.1.0",
  "type": "module",
  "exports": { ".": "./index.ts" }
}
'@ | Set-Content (Join-Path $PluginDest "package.json") -Encoding UTF8

foreach ($skill in @("persistent-memory", "learned-skill-capture")) {
    $dest = Join-Path $ConfigDir "skills\$skill"
    New-Item -ItemType Directory -Path $dest -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $CustomDir "config\skills\$skill\SKILL.md") -Destination (Join-Path $dest "SKILL.md") -Force
}
if (Test-Path (Join-Path $CustomDir "config\profile.ps1")) {
    $ProfilesRoot = if ($env:OPENCODE_PROFILES_DIR) { $env:OPENCODE_PROFILES_DIR } else { Join-Path $env:USERPROFILE ".config\opencode-profiles" }
    New-Item -ItemType Directory -Path $ProfilesRoot -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $CustomDir "config\profile.ps1") -Destination (Join-Path $ProfilesRoot "profile.ps1") -Force
}

# 3. Router Files
Copy-Item -Path (Join-Path $CustomDir "router\*") -Destination (Join-Path $ConfigDir "router") -Force

# 4. Memory Data & Learned Skills
Copy-Item -Path (Join-Path $CustomDir "memory\*") -Destination (Join-Path $DataDir "memory") -Force
Copy-Item -Path (Join-Path $CustomDir "memory\projects\*") -Destination (Join-Path $DataDir "memory\projects") -Force
Copy-Item -Path (Join-Path $CustomDir "memory\learned-skills\*") -Destination (Join-Path $DataDir "learned-skills") -Force

Write-Host "Success! All custom settings, memory, router, and themes installed to:" -ForegroundColor Green
Write-Host "  Config: $ConfigDir"
Write-Host "  Data  : $DataDir"
Write-Host ""
Write-Host "Next steps:" -ForegroundColor Yellow
Write-Host "  1. opencode service restart"
Write-Host "  2. pwsh $ConfigDir\router\start-router.ps1"
