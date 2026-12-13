#!/usr/bin/env bash
# verify-engine-runtime.sh: runs live signed sidecar engine runtime & OS renderer sandbox checks.
#   verify-engine-runtime.sh linux-bin <path/to/opencode-browser-engine>
#   verify-engine-runtime.sh macos <sign-engines-macos-arm64-dir>
#   verify-engine-runtime.sh windows <sign-engines-windows-dir>
. "$(dirname "$0")/lib.sh"

run_unix_probe() {
  python3 - "$@" <<'PY'
import ctypes, glob, http.server, json, os, shutil, socket, subprocess, sys, tempfile, threading, time

args = sys.argv[1:]
require = "--require-sandbox" in args
args = [a for a in args if a != "--require-sandbox"]
platform, bin_path = args[0], args[1]

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"<!doctype html><title>SandboxProbeOK</title><h1>OK</h1>"
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a): pass

def macos_procs():
    bundles = {os.path.dirname(os.path.dirname(f(bin_path))) for f in (os.path.abspath, os.path.realpath)}
    out = subprocess.check_output(["ps", "-axww", "-o", "pid=,ppid=,command="], text=True)
    return [(int(p[0]), int(p[1]), p[2]) for ln in out.splitlines() for p in [ln.strip().split(None, 2)]
            if len(p) == 3 and any(b in p[2] for b in bundles)]

def linux_tree(root):
    info = {}
    for stat in glob.glob("/proc/[0-9]*/stat"):
        pid = int(stat.split("/")[2])
        try:
            ppid = int(open(stat).read().rsplit(")", 1)[1].split()[1])
            cmd = open(f"/proc/{pid}/cmdline", "rb").read().split(b"\0")
            st = dict(l.split(":", 1) for l in open(f"/proc/{pid}/status").read().splitlines() if ":" in l)
        except (OSError, ValueError, IndexError):
            continue
        pt = next((c.decode(errors="replace")[7:] for c in cmd if c.startswith(b"--type=")), "browser")
        info[pid] = {"pid": pid, "ppid": ppid, "type": pt, "seccomp": st.get("Seccomp", "?").strip(), "nnp": st.get("NoNewPrivs", "?").strip()}
    out, q = [], [root]
    while q:
        p = q.pop(0)
        if p in info:
            out.append(info[p]); q.extend(k for k, v in info.items() if v["ppid"] == p)
    return out

work = tempfile.mkdtemp(prefix="opencode-sandbox-probe-")
sock_path, prof, err_path = os.path.join(work, "e.sock"), os.path.join(work, "profile"), os.path.join(work, "err.txt")
os.makedirs(prof, exist_ok=True)
srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
threading.Thread(target=srv.serve_forever, daemon=True).start()
env = os.environ.copy()
env.update({"OPENCODE_BROWSER_PROFILE": prof, "OPENCODE_RUNE_OTEL": "0"})
if platform == "macos":
    env["OPENCODE_BROWSER_MOCK_KEYCHAIN"] = "1"
else:
    env.pop("DISPLAY", None); env.pop("WAYLAND_DISPLAY", None)

err_file = open(err_path, "w")
proc = subprocess.Popen([bin_path, "--socket", sock_path, "--lang", "en-US"], env=env, stdout=subprocess.PIPE, stderr=err_file, text=True)
try:
    line = proc.stdout.readline() if proc.stdout else ""
    threading.Thread(target=lambda: list(proc.stdout), daemon=True).start()
    if line.strip() != "listening":
        raise RuntimeError(f"expected 'listening', got {line!r}")
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(25); sock.connect(sock_path)
    fp = sock.makefile("rwb", buffering=0)
    send = lambda o: fp.write((json.dumps(o) + "\n").encode())
    send({"type": "hello", "mach_service": None, "pid": os.getpid(), "prompts": True, "extensions": False, "download_save": True})
    title_ok, bpid, deadline = False, proc.pid, time.time() + 25
    while time.time() < deadline and not title_ok:
        raw = fp.readline()
        if not raw: raise RuntimeError("engine closed socket before page load")
        msg = json.loads(raw)
        if msg.get("type") == "ready":
            bpid = int(msg.get("pid", proc.pid))
            send({"type": "open_tab", "tab_id": 1, "url": f"http://127.0.0.1:{srv.server_address[1]}/", "width_pt": 640.0, "height_pt": 480.0, "scale": 1.0, "focused": True})
        elif msg.get("type") == "tab_update" and msg.get("tab", {}).get("title") == "SandboxProbeOK":
            title_ok = True
    if not title_ok: raise RuntimeError("probe page did not load")
    time.sleep(0.5)
    if platform == "macos":
        lib = ctypes.CDLL("/usr/lib/libSystem.B.dylib"); lib.sandbox_check.restype = ctypes.c_int
        rows = [(pid, lib.sandbox_check(ctypes.c_int(pid), ctypes.c_char_p(None), ctypes.c_int(0)) == 1, f"ppid={ppid}")
                for pid, ppid, cmd in macos_procs() if "--type=renderer" in cmd]
    else:
        procs = {p["pid"]: p for p in linux_tree(bpid)}
        rows = [(p["pid"], p["seccomp"] == "2" and p["nnp"] == "1", f"Seccomp={p['seccomp']} NoNewPrivs={p['nnp']}")
                for p in procs.values() if p["type"] == "renderer" or (p["type"] == "zygote" and (procs.get(p["ppid"]) or {}).get("type") == "zygote" and not any(c["ppid"] == p["pid"] for c in procs.values()))]
    for pid, ok, detail in rows:
        print(f"{platform}: renderer pid={pid} sandboxed={'yes' if ok else 'no'} {detail}")
    if require and (not rows or any(not ok for _, ok, _ in rows)):
        raise RuntimeError(f"sandbox check failed (rows={rows})")
    send({"type": "shutdown"}); sock.close()
except Exception as e:
    print(f"::error::{platform} probe failed: {e}", file=sys.stderr)
    err_file.flush()
    print(open(err_path, errors="replace").read()[-4000:], file=sys.stderr)
    sys.exit(1)
finally:
    srv.shutdown()
    try: proc.wait(timeout=10)
    except subprocess.TimeoutExpired: proc.kill(); proc.wait(timeout=10)
    err_file.close(); shutil.rmtree(work, ignore_errors=True)
PY
}

run_windows_probe() {
  local script="$work/win-probe.ps1"
  cat > "$script" <<'PS1'
param([string]$EngineDir)
$ErrorActionPreference = 'Stop'
$exe = Join-Path $EngineDir 'opencode-browser-engine.exe'
& icacls $EngineDir /grant '*S-1-15-2-2:(OI)(CI)(RX)' /grant '*S-1-15-2-1:(OI)(CI)(RX)' /T /Q
if ($LASTEXITCODE -ne 0) { throw "icacls LPAC grant failed on $EngineDir" }
Add-Type -TypeDefinition @'
using System; using System.Net; using System.Net.Sockets; using System.Runtime.InteropServices; using System.Text; using System.Threading;
public static class WinSbox {
  [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint a, bool b, int p);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
  [DllImport("advapi32.dll")] static extern bool OpenProcessToken(IntPtr p, uint a, out IntPtr t);
  [DllImport("advapi32.dll")] static extern bool GetTokenInformation(IntPtr t, int c, IntPtr b, int l, out int n);
  [DllImport("advapi32.dll")] static extern IntPtr GetSidSubAuthorityCount(IntPtr s);
  [DllImport("advapi32.dll")] static extern IntPtr GetSidSubAuthority(IntPtr s, uint i);
  public static TcpListener StartHttp(out int port) {
    var tcp = new TcpListener(IPAddress.Loopback, 0); tcp.Start(); port = ((IPEndPoint)tcp.LocalEndpoint).Port;
    new Thread(() => {
      byte[] body = Encoding.UTF8.GetBytes("<!doctype html><title>WinSandboxOK</title><h1>OK</h1>");
      byte[] hdr = Encoding.ASCII.GetBytes("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: " + body.Length + "\r\nConnection: close\r\n\r\n");
      try { while (true) { var c = tcp.AcceptTcpClient(); ThreadPool.QueueUserWorkItem(_ => {
        try { c.ReceiveTimeout = 2000; using (c) using (var s = c.GetStream()) { var b = new byte[4096]; if (s.Read(b, 0, b.Length) > 0) { s.Write(hdr, 0, hdr.Length); s.Write(body, 0, body.Length); } } } catch {}
      }); } } catch {}
    }) { IsBackground = true }.Start();
    return tcp;
  }
  public static string Inspect(int pid) {
    IntPtr hp = OpenProcess(0x1000, false, pid); if (hp == IntPtr.Zero) return "err_proc";
    try {
      IntPtr ht; if (!OpenProcessToken(hp, 8, out ht)) return "err_tok";
      try {
        int n = 0; GetTokenInformation(ht, 25, IntPtr.Zero, 0, out n); IntPtr b = Marshal.AllocHGlobal(n); uint rid = 0xFFFF;
        try { if (GetTokenInformation(ht, 25, b, n, out n)) { IntPtr sid = Marshal.ReadIntPtr(b, 0); rid = (uint)Marshal.ReadInt32(GetSidSubAuthority(sid, (uint)(Marshal.ReadByte(GetSidSubAuthorityCount(sid)) - 1))); } } finally { Marshal.FreeHGlobal(b); }
        int rn = 0; GetTokenInformation(ht, 11, IntPtr.Zero, 0, out rn); int rs = 0;
        if (rn > 0) { IntPtr rb = Marshal.AllocHGlobal(rn); try { if (GetTokenInformation(ht, 11, rb, rn, out rn)) rs = Marshal.ReadInt32(rb, 0); } finally { Marshal.FreeHGlobal(rb); } }
        return rid + ":" + rs;
      } finally { CloseHandle(ht); }
    } finally { CloseHandle(hp); }
  }
}
'@
$probe = Join-Path ([IO.Path]::GetTempPath()) "win-sbox-$PID"
$prof = Join-Path $probe 'profile'; $sockPath = Join-Path $probe 'e.sock'
New-Item -ItemType Directory -Force -Path $prof | Out-Null
$port = 0; $tcp = [WinSbox]::StartHttp([ref]$port)
$psi = [Diagnostics.ProcessStartInfo]::new($exe, "--socket `"$sockPath`" --lang en-US")
$psi.UseShellExecute = $false; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
$psi.Environment['OPENCODE_BROWSER_PROFILE'] = $prof; $psi.Environment['OPENCODE_RUNE_OTEL'] = '0'
$proc = [Diagnostics.Process]::Start($psi)
try {
  if ($proc.StandardOutput.ReadLine() -ne 'listening') { throw "Engine failed to listen: $($proc.StandardError.ReadToEnd())" }
  $sock = [Net.Sockets.Socket]::new([Net.Sockets.AddressFamily]::Unix, [Net.Sockets.SocketType]::Stream, [Net.Sockets.ProtocolType]::Unspecified)
  $sock.ReceiveTimeout = 25000; $sock.Connect([Net.Sockets.UnixDomainSocketEndPoint]::new($sockPath))
  $ns = [Net.Sockets.NetworkStream]::new($sock, $true)
  $wr = [IO.StreamWriter]::new($ns, [Text.UTF8Encoding]::new($false)); $wr.NewLine = "`n"; $wr.AutoFlush = $true
  $rd = [IO.StreamReader]::new($ns, [Text.UTF8Encoding]::new($false))
  $wr.WriteLine((@{ type = 'hello'; mach_service = $null; pid = $PID; prompts = $true; extensions = $false; download_save = $true } | ConvertTo-Json -Compress))
  $titleOk = $false; $bpid = $proc.Id; $dl = [DateTime]::UtcNow.AddSeconds(25)
  while ([DateTime]::UtcNow -lt $dl -and -not $titleOk) {
    $ln = $rd.ReadLine(); if (-not $ln) { break }; $m = $ln | ConvertFrom-Json
    if ($m.type -eq 'ready') {
      if ($m.pid) { $bpid = [int]$m.pid }
      $wr.WriteLine((@{ type = 'open_tab'; tab_id = 1; url = "http://127.0.0.1:$port/"; width_pt = 640.0; height_pt = 480.0; scale = 1.0; focused = $true } | ConvertTo-Json -Compress))
    } elseif ($m.type -eq 'tab_update' -and $m.tab.title -eq 'WinSandboxOK') { $titleOk = $true }
  }
  if (-not $titleOk) { throw 'Windows sandbox probe page did not load' }
  Start-Sleep -Milliseconds 500
  $renderers = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $bpid" | Where-Object { $_.CommandLine -match '--type=renderer' })
  if ($renderers.Count -eq 0) { throw 'No sandboxed Windows renderer found' }
  foreach ($r in $renderers) {
    $res = [WinSbox]::Inspect([int]$r.ProcessId); Write-Host "windows: renderer=$($r.ProcessId) rid:restricted=$res"
    $parts = $res -split ':'; if ([int]$parts[0] -ne 0 -or [int]$parts[1] -lt 1) { throw "Renderer $($r.ProcessId) unsandboxed ($res)" }
  }
  $wr.WriteLine((@{ type = 'shutdown' } | ConvertTo-Json -Compress)); $ns.Close()
} finally {
  $tcp.Stop(); if (-not $proc.WaitForExit(10000)) { $proc.Kill($true) }; Remove-Item -Recurse -Force $probe -ErrorAction SilentlyContinue
}
PS1
  pwsh -NoProfile -File "$(cygpath -w "$script")" -EngineDir "$1"
}

mode=${1:-} arg=${2:-}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

case "$mode" in
  linux-bin)
    [ -x "$arg" ] || die "Missing Linux engine binary: $arg"
    run_unix_probe linux "$arg"
    ;;
  macos)
    req='anchor apple generic and certificate leaf[subject.OU] = "5NZ4Q7NXJ4" and notarized'
    if [ "${BROWSER_ENGINE:-false}" = true ]; then
      cef_zip="$arg/OpenCode-Browser-CEF-$CEF_VERSION-macos-arm64.zip"
      if [ "${BROWSER_CEF:-false}" != true ]; then
        cef_zip="$work/cef.zip"
        bash "$release_dir/engine-feed.sh" --resolve-cef macos-arm64-cef --cef-version "$CEF_VERSION" --download "$cef_zip" > /dev/null
      fi
      mkdir -p "$work/split" "$work/cef" "$work/combined"
      /usr/bin/ditto -x -k --norsrc "$arg/OpenCode-Browser-Engine-Wrapper-$BROWSER_VERSION-macos-arm64.zip" "$work/split"
      /usr/bin/ditto -x -k --norsrc "$cef_zip" "$work/cef"
      app="$work/split/OpenCode Browser Engine.app"
      cp -cR "$work/cef/Chromium Embedded Framework.framework" "$app/Contents/Frameworks/Chromium Embedded Framework.framework"
      xcrun stapler validate "$app"
      codesign --verify --deep --strict -R="$req" "$app"
      run_unix_probe macos "$app/Contents/MacOS/opencode-browser-engine" --require-sandbox
      /usr/bin/ditto -x -k --norsrc "$arg/OpenCode-Browser-Engine-$BROWSER_VERSION-macos-arm64.zip" "$work/combined"
      xcrun stapler validate "$work/combined/OpenCode Browser Engine.app"
      codesign --verify --deep --strict -R="$req" "$work/combined/OpenCode Browser Engine.app"
    fi
    if [ "${OFFICE_ENGINE:-false}" = true ]; then
      mkdir -p "$work/office"
      /usr/bin/ditto -x -k --norsrc "$arg/OpenCode-Office-Engine-$OFFICE_VERSION-macos-arm64.zip" "$work/office"
      xcrun stapler validate "$work/office/OpenCode Office Engine.app"
      codesign --verify --deep --strict -R="$req" "$work/office/OpenCode Office Engine.app"
      "$work/office/OpenCode Office Engine.app/Contents/MacOS/opencode-office-engine" --self-check
    fi
    ;;
  windows)
    dir=$(posix "$arg")
    tar_exe="$(posix "${SYSTEMROOT:-C:\\Windows}")/System32/tar.exe"
    if [ "${BROWSER_ENGINE:-false}" = true ]; then
      cef_tar="$dir/OpenCode-Browser-CEF-$CEF_VERSION-windows-x64.tar.zst"
      if [ "${BROWSER_CEF:-false}" != true ]; then
        cef_tar="$work/cef.tar.zst"
        bash "$release_dir/engine-feed.sh" --resolve-cef windows-x64-cef --cef-version "$CEF_VERSION" --download "$cef_tar" > /dev/null
      fi
      mkdir -p "$work/split"
      "$tar_exe" -xf "$(cygpath -w "$cef_tar")" -C "$(cygpath -w "$work/split")"
      "$tar_exe" -xf "$(cygpath -w "$dir/OpenCode-Browser-Engine-Wrapper-$BROWSER_VERSION-windows-x64.tar.zst")" -C "$(cygpath -w "$work/split")"
      run_windows_probe "$(cygpath -w "$work/split/OpenCode Browser Engine")"
    fi
    if [ "${OFFICE_ENGINE:-false}" = true ]; then
      mkdir -p "$work/office"
      "$tar_exe" -xf "$(cygpath -w "$dir/OpenCode-Office-Engine-$OFFICE_VERSION-windows-x64.tar.zst")" -C "$(cygpath -w "$work/office")"
      "$work/office/OpenCode Office Engine/opencode-office-engine.exe" --self-check
    fi
    ;;
  *) die "Usage: verify-engine-runtime.sh <linux-bin|macos|windows> <path>" ;;
esac