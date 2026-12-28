<#
.SYNOPSIS
  OpenCode profile switcher (Windows PowerShell).

.DESCRIPTION
  Profiles isolate OpenCode config, sessions, memory, skills and MCP/tool settings by
  pointing XDG_CONFIG_HOME / XDG_DATA_HOME / OPENCODE_CONFIG_DIR at profile folders.
  Registry: ~/.config/opencode-profiles/profiles.json (override with OPENCODE_PROFILES_DIR).

.EXAMPLE
  .\profile.ps1 list
  .\profile.ps1 create work --from default --config-only
  .\profile.ps1 create full --from default --sessions
  .\profile.ps1 switch work
  .\profile.ps1 run                       # launch OpenCode with the active profile
  .\profile.ps1 run work -- run "hello"   # launch a specific profile, pass args to opencode
  .\profile.ps1 env work                  # print PowerShell lines to set env in this shell
#>
param(
    [Parameter(Position = 0)][string]$Command = "list",
    [Parameter(Position = 1)][string]$Name,
    [Parameter(ValueFromRemainingArguments = $true)][string[]]$Rest
)

$ErrorActionPreference = "Stop"
if (-not $Rest) { $Rest = @() }

# ---- flag parsing from remaining arguments -----------------------------------
$FromSource = $null
$IncludeSessions = $false
$Purge = $false
$ConfigOnly = $false
$PassArgs = @()
$i = 0
while ($i -lt $Rest.Count) {
    $a = $Rest[$i]
    switch -Regex ($a) {
        '^--from$' { if ($i + 1 -lt $Rest.Count) { $FromSource = $Rest[$i + 1]; $i++ } }
        '^--from=(.+)$' { $FromSource = $Matches[1] }
        '^--sessions$' { $IncludeSessions = $true }
        '^--config-only$' { $ConfigOnly = $true }
        '^--purge$' { $Purge = $true }
        '^--$' { $PassArgs = @($Rest[($i + 1)..($Rest.Count - 1)]); $i = $Rest.Count }
        default { if ($Command -eq "run") { $PassArgs += $a } }
    }
    $i++
}

$ProfilesRoot = if ($env:OPENCODE_PROFILES_DIR) { $env:OPENCODE_PROFILES_DIR } else { Join-Path $env:USERPROFILE ".config\opencode-profiles" }
$IndexFile = Join-Path $ProfilesRoot "profiles.json"
$HomeDir = $env:USERPROFILE
$OpenCodeExe = if ($env:OPENCODE_EXE) { $env:OPENCODE_EXE } else { Join-Path $HomeDir ".opencode\bin\opencode.exe" }

function Get-Registry {
    if (Test-Path $IndexFile) {
        try {
            $r = Get-Content $IndexFile -Raw -Encoding UTF8 | ConvertFrom-Json
            if (-not $r.profiles) { $r | Add-Member -NotePropertyName profiles -NotePropertyValue @() -Force }
            return $r
        } catch { }
    }
    return [pscustomobject]@{ version = 1; active = "default"; profiles = @() }
}

function Save-Registry($reg) {
    if (-not (Test-Path $ProfilesRoot)) { New-Item -ItemType Directory -Path $ProfilesRoot -Force | Out-Null }
    $reg | ConvertTo-Json -Depth 6 | Set-Content $IndexFile -Encoding UTF8
}

function Get-ProfilePaths([string]$n) {
    if ($n -eq "default") {
        $cfgHome = Join-Path $HomeDir ".config"
        $dataHome = Join-Path $HomeDir ".local\share"
    } else {
        $cfgHome = Join-Path (Join-Path $ProfilesRoot $n) "config"
        $dataHome = Join-Path (Join-Path $ProfilesRoot $n) "data"
    }
    return [pscustomobject]@{
        configHome = $cfgHome
        dataHome   = $dataHome
        configDir  = Join-Path $cfgHome "opencode"
        dataDir    = Join-Path $dataHome "opencode"
    }
}

function Set-ProfileEnv([string]$n) {
    $p = Get-ProfilePaths $n
    $env:XDG_CONFIG_HOME = $p.configHome
    $env:XDG_DATA_HOME = $p.dataHome
    $env:OPENCODE_CONFIG_DIR = $p.configDir
}

function Copy-Tree([string]$src, [string]$dest, [string[]]$skipNames, [bool]$skipDb) {
    if (-not (Test-Path $src)) { return }
    New-Item -ItemType Directory -Path $dest -Force | Out-Null
    foreach ($item in Get-ChildItem -LiteralPath $src -Force) {
        if ($skipNames -contains $item.Name) { continue }
        if (-not $item.PSIsContainer -and $item.Name -eq "service.json") { continue }
        if (-not $item.PSIsContainer -and $skipDb -and $item.Name -like "opencode.db*") { continue }
        $target = Join-Path $dest $item.Name
        if ($item.PSIsContainer) { Copy-Tree $item.FullName $target $skipNames $skipDb }
        else { Copy-Item -LiteralPath $item.FullName -Destination $target -Force }
    }
}

function Ensure-PluginEntry([string]$configDir) {
    # If a copy of the plugin exists under <configDir>/plugins/persistent-memory it is
    # auto-discovered; only add an explicit path entry otherwise.
    if (Test-Path (Join-Path $configDir "plugins\persistent-memory\index.ts")) { return }
    $pluginPath = if ($env:OPENCODE_PLUGIN_PATH) { $env:OPENCODE_PLUGIN_PATH } else { Join-Path (Join-Path $HomeDir ".config\opencode") "plugins\persistent-memory" }
    if (-not (Test-Path $pluginPath)) { return }
    $file = Join-Path $configDir "opencode.json"
    $cfg = $null
    if (Test-Path $file) {
        try { $cfg = Get-Content $file -Raw -Encoding UTF8 | ConvertFrom-Json } catch { return }
    }
    if (-not $cfg) { $cfg = [pscustomobject]@{} }
    $names = @($cfg.PSObject.Properties | ForEach-Object { $_.Name })
    if ($names -notcontains '$schema') { $cfg | Add-Member -NotePropertyName '$schema' -NotePropertyValue "https://opencode.ai/config.json" -Force }
    if ($names -notcontains 'plugins') { $cfg | Add-Member -NotePropertyName plugins -NotePropertyValue @() -Force }
    $list = @($cfg.plugins)
    if ($list -notcontains $pluginPath) { $list += $pluginPath }
    $cfg.plugins = $list
    $cfg | ConvertTo-Json -Depth 10 | Set-Content $file -Encoding UTF8
}

switch ($Command.ToLower()) {
    "list" {
        $reg = Get-Registry
        Write-Host "OpenCode profiles (active: $($reg.active))" -ForegroundColor Cyan
        foreach ($n in @("default") + @($reg.profiles | ForEach-Object { $_.name })) {
            $p = Get-ProfilePaths $n
            $marker = if ($n -eq $reg.active) { "->" } else { "  " }
            $color = if ($n -eq $reg.active) { "Green" } else { "White" }
            Write-Host "$marker $n" -ForegroundColor $color
            Write-Host "     config: $($p.configDir)"
            Write-Host "     data:   $($p.dataDir)"
        }
    }

    "create" {
        if (-not $Name) { Write-Host "Usage: profile.ps1 create <name> [--from <profile|default>] [--sessions] [--config-only]" -ForegroundColor Red; exit 1 }
        if ($Name -notmatch '^[a-z0-9][a-z0-9_-]{0,30}$') { Write-Host "Error: name must be lowercase letters/digits/_/-" -ForegroundColor Red; exit 1 }
        $reg = Get-Registry
        if (@($reg.profiles) | Where-Object { $_.name -eq $Name }) { Write-Host "Error: profile '$Name' already exists" -ForegroundColor Red; exit 1 }
        $p = Get-ProfilePaths $Name
        New-Item -ItemType Directory -Path $p.configDir -Force | Out-Null
        New-Item -ItemType Directory -Path $p.dataDir -Force | Out-Null

        if ($FromSource) {
            if ($FromSource -ne "default" -and -not (@($reg.profiles) | Where-Object { $_.name -eq $FromSource })) {
                Write-Host "Error: source profile '$FromSource' not found" -ForegroundColor Red; exit 1
            }
            $sp = Get-ProfilePaths $FromSource
            $skip = @("log", "tool-output", "shell", "repos", "worktree", "node_modules", ".git")
            Copy-Tree $sp.configDir $p.configDir $skip $false
            Remove-Item -LiteralPath (Join-Path $p.configDir "service.json") -Force -ErrorAction SilentlyContinue
            if (-not $ConfigOnly) {
                Copy-Tree $sp.dataDir $p.dataDir $skip (-not $IncludeSessions)
                Write-Host "Copied config and data from '$FromSource'" -ForegroundColor Cyan
            } else {
                Write-Host "Copied config only from '$FromSource' (clean memory/sessions)" -ForegroundColor Cyan
            }
        }
        Ensure-PluginEntry $p.configDir
        $rec = [pscustomobject]@{ name = $Name; createdAt = (Get-Date).ToString("o"); copiedFrom = $FromSource }
        $reg.profiles = @($reg.profiles) + $rec
        Save-Registry $reg
        Write-Host "Created profile '$Name'" -ForegroundColor Green
    }

    "switch" {
        if (-not $Name) { Write-Host "Usage: profile.ps1 switch <name>" -ForegroundColor Red; exit 1 }
        $reg = Get-Registry
        if ($Name -ne "default" -and -not (@($reg.profiles) | Where-Object { $_.name -eq $Name })) {
            Write-Host "Error: profile '$Name' not found. Available: default, $(@($reg.profiles | ForEach-Object { $_.name }) -join ', ')" -ForegroundColor Red; exit 1
        }
        $reg.active = $Name
        Save-Registry $reg
        Write-Host "Active profile: $Name (applies on next launch: profile.ps1 run)" -ForegroundColor Green
    }

    "delete" {
        if (-not $Name) { Write-Host "Usage: profile.ps1 delete <name> [--purge]" -ForegroundColor Red; exit 1 }
        if ($Name -eq "default") { Write-Host "Error: the default profile cannot be deleted" -ForegroundColor Red; exit 1 }
        $reg = Get-Registry
        $before = @($reg.profiles).Count
        $reg.profiles = @($reg.profiles | Where-Object { $_.name -ne $Name })
        if (@($reg.profiles).Count -eq $before) { Write-Host "Error: profile '$Name' not found" -ForegroundColor Red; exit 1 }
        if ($reg.active -eq $Name) { $reg.active = "default" }
        Save-Registry $reg
        if ($Purge) { Remove-Item -LiteralPath (Join-Path $ProfilesRoot $Name) -Recurse -Force -ErrorAction SilentlyContinue }
        Write-Host "Deleted profile '$Name'$(if ($Purge) { ' (data purged)' } else { ' (data kept)' })" -ForegroundColor Yellow
    }

    "env" {
        $target = if ($Name) { $Name } else { (Get-Registry).active }
        $p = Get-ProfilePaths $target
        Write-Host "`$env:XDG_CONFIG_HOME = `"$($p.configHome)`""
        Write-Host "`$env:XDG_DATA_HOME = `"$($p.dataHome)`""
        Write-Host "`$env:OPENCODE_CONFIG_DIR = `"$($p.configDir)`""
    }

    "run" {
        $reg = Get-Registry
        $target = $reg.active
        if ($Name) {
            $isProfile = ($Name -eq "default") -or [bool](@($reg.profiles) | Where-Object { $_.name -eq $Name })
            if ($isProfile) { $target = $Name }
            else { $PassArgs = @($Name) + $PassArgs }
        }
        if ($target -ne "default" -and -not (@($reg.profiles) | Where-Object { $_.name -eq $target })) {
            Write-Host "Error: profile '$target' not found" -ForegroundColor Red; exit 1
        }
        Set-ProfileEnv $target
        if (-not (Test-Path $OpenCodeExe)) { Write-Host "Error: opencode.exe not found at $OpenCodeExe (set OPENCODE_EXE)" -ForegroundColor Red; exit 1 }
        Write-Host "Launching OpenCode with profile '$target'" -ForegroundColor Cyan
        & $OpenCodeExe @PassArgs
    }

    default {
        Write-Host "Usage: profile.ps1 <list|create|switch|delete|env|run> [name] [options]"
        Write-Host "  list                                             show profiles"
        Write-Host "  create <name> [--from <src>] [--sessions] [--config-only]"
        Write-Host "  switch <name>                                    set active profile"
        Write-Host "  delete <name> [--purge]                          delete profile"
        Write-Host "  env [name]                                       print env lines for current shell"
        Write-Host "  run [name] [-- opencode args...]                 launch OpenCode with profile env"
    }
}
