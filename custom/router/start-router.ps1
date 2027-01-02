# Starts the LiteLLM router proxy with all provider API keys loaded from the
# user's environment. Safe to run repeatedly: an already-running proxy on the
# target port makes this exit quietly.
$dir = Split-Path -Parent $MyInvocation.MyCommand.Path
$port = 4000

try {
    $r = Invoke-WebRequest -Uri "http://127.0.0.1:$port/health/liveliness" -TimeoutSec 3 -UseBasicParsing
    if ($r.StatusCode -eq 200) { exit 0 }
} catch { }

# Load user-level env vars (provider API keys) into this process
$userEnv = Get-Item -Path 'HKCU:\Environment' -ErrorAction SilentlyContinue
if ($userEnv) {
    $userEnv.GetValueNames() | ForEach-Object {
        Set-Item -Path "env:$_" -Value $userEnv.GetValue($_)
    }
}

$keyFile = Join-Path $dir 'master.key'
if (Test-Path $keyFile) {
    $env:LITELLM_MASTER_KEY = (Get-Content $keyFile -Raw).Trim()
}

$py = Join-Path $dir 'venv\Scripts\litellm.exe'
$cfg = Join-Path $dir 'config.yaml'
$out = Join-Path $dir 'proxy.out.log'
$err = Join-Path $dir 'proxy.err.log'

Start-Process -FilePath $py `
    -ArgumentList @('--config', $cfg, '--port', "$port", '--host', '127.0.0.1') `
    -WorkingDirectory $dir `
    -WindowStyle Hidden `
    -RedirectStandardOutput $out `
    -RedirectStandardError $err | Out-Null
exit 0
