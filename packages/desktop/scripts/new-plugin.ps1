<#
.SYNOPSIS
  5-second scaffolder for OpenCode (Rune) PsychoScript plugins (.ts, .tsx, or .js).

.DESCRIPTION
  Thin PowerShell wrapper around scripts/new-plugin.mjs using Bun (preferred) or Node.js >= 18.

.EXAMPLE
  pwsh scripts/new-plugin.ps1 hello-demo
  pwsh scripts/new-plugin.ps1 hello-demo --tsx --dir .\my-plugins
  pwsh scripts/new-plugin.ps1 hello-demo --ts --dir .\my-plugins
#>
$ErrorActionPreference = 'Stop'
$script = Join-Path $PSScriptRoot 'new-plugin.mjs'

$js = (Get-Command bun -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
if ($js) {
  & $js --version *> $null
  if ($LASTEXITCODE -ne 0) { $js = $null }
}
if (-not $js) {
  $node = (Get-Command node -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
  if ($node) {
    $ver = (& $node --version 2>$null)
    if ($LASTEXITCODE -eq 0 -and $ver -match '^v(\d+)' -and [int]$Matches[1] -ge 18) {
      $js = $node
    }
  }
}
if (-not $js) {
  Write-Error 'new-plugin requires bun or node >= 18 on PATH (neither working runtime was found)'
  exit 127
}

& $js $script @Args
exit $LASTEXITCODE