// Shared helpers for resolving variant executables, preparing isolated homes matching
// `packages/desktop/strobe.json`, quoting CLI arguments, and reading `--launch-marks` output.
import { existsSync, mkdirSync, readdirSync, realpathSync, rmSync, statSync } from "node:fs"
import { basename, dirname, join, resolve } from "node:path"

export interface VariantContext {
  exe: string | null
  root: string
  variant: "base" | "head"
}

export interface ResolvedApp {
  exe: string
  appBundle: string | null
  dir: string
}

export interface LaunchMark {
  name: string
  nsSinceCreate: number
  epochMs: number
}

const EXCLUDED_MAC_BINARIES = new Set([
  "opencode-cli",
  "opencode-pty",
  "opencode-browser-engine",
  "opencode-office-engine",
])

const EXCLUDED_WIN_BINARIES = new Set(["opencode.exe", "ssh.exe", "wsl.exe"])

const PREFERRED_MAC_BINARIES = [
  "opencode-desktop",
  "OpenCode",
  "OpenCode Dev",
  "opencode-dev",
  "opencode-rune",
]

const ISOLATED_UNSET_PREFIXES = ["OPENCODE_", "OTEL_", "SENTRY_", "RUNE_", "WGPU_", "XDG_"]

const ISOLATED_DIRS = [
  "home/AppData/Roaming",
  "home/AppData/Local",
  "home/Documents",
  "tmp",
  "xdg/state",
  "xdg/config",
  "xdg/data",
  "xdg/cache",
]

/**
 * Resolves the target desktop executable for a Strobe variant.
 *
 * Strobe `cli()` targets require a folder variant (`--base <dir> --head <dir>`) rather than
 * `exe:<path>`. Callers may also pass `OPENCODE_PERF_BASE_EXE` / `OPENCODE_PERF_HEAD_EXE` (or
 * `OPENCODE_PERF_EXE` for single-variant checks), and `ctx.exe` is honored when populated.
 */
export function resolveVariantExe(ctx: VariantContext): string {
  const fromEnv = ctx.variant === "base" ? process.env.OPENCODE_PERF_BASE_EXE : process.env.OPENCODE_PERF_HEAD_EXE
  const explicit = ctx.exe ?? fromEnv ?? process.env.OPENCODE_PERF_EXE
  if (explicit) return resolveAppExecutable(resolve(explicit)).exe

  const root = resolve(ctx.root)
  const found = findExecutableInDir(root)
  if (found) return found

  const releaseDir = join(root, "target", "release")
  const inRelease = existsSync(releaseDir) ? findExecutableInDir(releaseDir) : null
  if (inRelease) return inRelease

  throw new Error(
    `could not find desktop executable for ${ctx.variant} in ${root}; pass --${ctx.variant} <folder-containing-exe> or set ${ctx.variant === "base" ? "OPENCODE_PERF_BASE_EXE" : "OPENCODE_PERF_HEAD_EXE"}`,
  )
}

/** Resolves a file path or macOS `.app` bundle directory to its primary desktop executable. */
export function resolveAppExecutable(targetPath: string): ResolvedApp {
  const full = resolve(targetPath)
  if (!existsSync(full)) throw new Error(`desktop target does not exist: ${full}`)

  const st = statSync(full)
  if (st.isDirectory()) {
    if (full.endsWith(".app")) return resolveMacBundle(full)
    const found = findExecutableInDir(full)
    if (!found) throw new Error(`no desktop executable found inside ${full}`)
    return resolveAppExecutable(found)
  }

  return {
    exe: full,
    appBundle: enclosingAppBundle(full),
    dir: dirname(full),
  }
}

/** Returns the sibling companion `.dll` next to a thin Windows `.exe`, or null when absent. */
export function findCompanionDll(exePath: string): string | null {
  if (!/\.exe$/i.test(exePath)) return null
  const dll = exePath.replace(/\.exe$/i, ".dll")
  return existsSync(dll) ? dll : null
}

/** Creates an isolated profile folder tree matching `packages/desktop/strobe.json`. */
export function prepareIsolatedHome(home: string): void {
  for (const rel of ISOLATED_DIRS) mkdirSync(join(home, rel), { recursive: true })
}

/** Builds a clean isolated environment matching `packages/desktop/strobe.json` plus `extra`. */
export function buildIsolatedEnv(home: string, extra: Record<string, string> = {}): Record<string, string> {
  prepareIsolatedHome(home)
  const env: Record<string, string> = {}
  for (const [key, value] of Object.entries(process.env)) {
    if (value === undefined) continue
    if (shouldUnsetEnv(key)) continue
    env[key] = value
  }
  return {
    ...env,
    RUNE_DIRS_ROOT: home,
    OPENCODE_RUNE_HOME: home,
    HOME: join(home, "home"),
    USERPROFILE: join(home, "home"),
    APPDATA: join(home, "home", "AppData", "Roaming"),
    LOCALAPPDATA: join(home, "home", "AppData", "Local"),
    XDG_STATE_HOME: join(home, "xdg", "state"),
    XDG_CONFIG_HOME: join(home, "xdg", "config"),
    XDG_DATA_HOME: join(home, "xdg", "data"),
    XDG_CACHE_HOME: join(home, "xdg", "cache"),
    TEMP: join(home, "tmp"),
    TMP: join(home, "tmp"),
    TMPDIR: join(home, "tmp"),
    OPENCODE_SERVER_PASSWORD: "parity-harness",
    OPENCODE_RUNE_OTEL: "0",
    OPENCODE_RUNE_HOLD_UPDATER_DORMANT: "1",
    OPENCODE_BROWSER_MOCK_KEYCHAIN: "1",
    RUNE_PERF_WARN: "0",
    ...extra,
  }
}

export interface WindowsSweepOptions {
  /** Isolated temporary directory owned by this benchmark run. */
  work: string
  /** Optional unique `--app-id` token passed to the launched desktop process. */
  appId?: string
  /** Known PIDs spawned or discovered during this run (including exited parents of orphans). */
  seedPids?: Iterable<number>
  /** Subset of `seedPids` already observed to have exited (used only as parent-PID seeds). */
  exitedSeedPids?: Iterable<number>
  /** Caller PID treated as the root anchor (defaults to `process.pid`). */
  selfPid?: number
  /** Bounded wall-clock budget in milliseconds (defaults to `5000`). */
  timeoutMs?: number
}

const WIN_KILL_POLL_MS = 25
const WIN_KILL_TIMEOUT_MS = 5_000
const WIN_SWEEP_TIMEOUT_MS = 5_000

// All dynamic parameters arrive via `OPENCODE_SWEEP_*` environment variables so paths containing
// spaces, quotes, `$`, or regex metacharacters are never interpolated into PowerShell source.
// Compatible with both Windows PowerShell 5.1 and PowerShell 7+.
const WIN_SWEEP_SCRIPT = String.raw`
$ProgressPreference = 'SilentlyContinue'
$ErrorActionPreference = 'SilentlyContinue'

$selfPid = 0
if (-not [int]::TryParse($env:OPENCODE_SWEEP_SELF_PID, [ref]$selfPid) -or $selfPid -le 0) { exit 0 }

$timeoutMs = 5000
[void][int]::TryParse($env:OPENCODE_SWEEP_TIMEOUT_MS, [ref]$timeoutMs)
if ($timeoutMs -lt 100) { $timeoutMs = 100 }
if ($timeoutMs -gt 30000) { $timeoutMs = 30000 }

$roots = [System.Collections.Generic.HashSet[int]]::new()
[void]$roots.Add($selfPid)
if (-not [string]::IsNullOrEmpty($env:OPENCODE_SWEEP_SEED_PIDS)) {
  foreach ($tok in $env:OPENCODE_SWEEP_SEED_PIDS.Split(',')) {
    $p = 0
    if ([int]::TryParse($tok.Trim(), [ref]$p) -and $p -gt 0) {
      [void]$roots.Add($p)
    }
  }
}

$exitedSeeds = [System.Collections.Generic.HashSet[int]]::new()
if (-not [string]::IsNullOrEmpty($env:OPENCODE_SWEEP_EXITED_PIDS)) {
  foreach ($tok in $env:OPENCODE_SWEEP_EXITED_PIDS.Split(',')) {
    $p = 0
    if ([int]::TryParse($tok.Trim(), [ref]$p) -and $p -gt 0) {
      [void]$exitedSeeds.Add($p)
    }
  }
}

$workPrefixes = [System.Collections.Generic.List[string]]::new()
$workRegexes = [System.Collections.Generic.List[regex]]::new()
foreach ($rawWork in @($env:OPENCODE_SWEEP_WORK, $env:OPENCODE_SWEEP_WORK_RAW)) {
  if ([string]::IsNullOrEmpty($rawWork)) { continue }
  $norm = $rawWork.Replace('/', '\')
  if ($norm.StartsWith('\\?\')) { $norm = $norm.Substring(4) }
  $norm = $norm.TrimEnd('\')
  if ($norm -notmatch '^(?:[A-Za-z]:\\|\\\\[^\\]+\\[^\\]+\\)') { continue }
  $parts = @($norm.Split('\') | Where-Object { $_ -ne '' })
  if ($parts.Count -lt 3) { continue }
  $prefix = $norm + '\'
  $seen = $false
  foreach ($existing in $workPrefixes) {
    if ($existing.Equals($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
      $seen = $true
      break
    }
  }
  if (-not $seen) {
    [void]$workPrefixes.Add($prefix)
    $pat = '(?:^|[\s"''=,;])' + [regex]::Escape($norm) + '(?:\\|$|[\s"''=,;])'
    [void]$workRegexes.Add([regex]::new($pat, [System.Text.RegularExpressions.RegexOptions]::IgnoreCase))
  }
}

$appIdRe = $null
if (-not [string]::IsNullOrEmpty($env:OPENCODE_SWEEP_APP_ID)) {
  $pat = '(?:^|[\s"''=])' + [regex]::Escape($env:OPENCODE_SWEEP_APP_ID) + '(?:$|[\s"''])'
  $appIdRe = [regex]::new($pat, [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
}

$sw = [System.Diagnostics.Stopwatch]::StartNew()
$selfCreated = $null
$protected = [System.Collections.Generic.HashSet[int]]::new()
[void]$protected.Add($PID)
[void]$protected.Add($selfPid)

while ($sw.ElapsedMilliseconds -lt $timeoutMs) {
  $procs = @(Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,Name,ExecutablePath,CommandLine,CreationDate)
  if ($procs.Count -eq 0) { break }

  $byId = [System.Collections.Generic.Dictionary[int, object]]::new()
  $byParent = [System.Collections.Generic.Dictionary[int, System.Collections.Generic.List[int]]]::new()
  foreach ($p in $procs) {
    if ($null -eq $p -or $null -eq $p.ProcessId) { continue }
    $id = [int]$p.ProcessId
    if ($id -le 0) { continue }
    $byId[$id] = $p
    if ($null -ne $p.ParentProcessId) {
      $ppid = [int]$p.ParentProcessId
      if ($ppid -gt 0 -and $ppid -ne $id) {
        $list = $null
        if (-not $byParent.TryGetValue($ppid, [ref]$list)) {
          $list = [System.Collections.Generic.List[int]]::new()
          $byParent[$ppid] = $list
        }
        [void]$list.Add($id)
      }
    }
  }

  if ($null -eq $selfCreated) {
    $selfProc = $null
    if (-not $byId.TryGetValue($selfPid, [ref]$selfProc) -or $null -eq $selfProc.CreationDate) {
      break
    }
    $selfCreated = $selfProc.CreationDate.ToUniversalTime()
  }

  # Protect the sweeper, runner, and their ancestor chains against matching.
  foreach ($anchor in @($PID, $selfPid)) {
    $cur = $anchor
    for ($depth = 0; $depth -lt 64; $depth++) {
      $node = $null
      if (-not $byId.TryGetValue($cur, [ref]$node) -or $null -eq $node.ParentProcessId) { break }
      $ppid = [int]$node.ParentProcessId
      if ($ppid -le 0 -or -not $protected.Add($ppid)) { break }
      $cur = $ppid
    }
  }

  $targets = [System.Collections.Generic.HashSet[int]]::new()
  $queue = [System.Collections.Generic.Queue[int]]::new()

  foreach ($r in $roots) {
    if (-not $protected.Contains($r) -and -not $exitedSeeds.Contains($r) -and $byId.ContainsKey($r)) {
      $rp = $byId[$r]
      if ($null -ne $rp.CreationDate -and $rp.CreationDate.ToUniversalTime() -ge $selfCreated) {
        [void]$targets.Add($r)
      }
    }
    $queue.Enqueue($r)
  }

  foreach ($p in $procs) {
    if ($null -eq $p -or $null -eq $p.ProcessId -or $null -eq $p.CreationDate) { continue }
    $id = [int]$p.ProcessId
    if ($id -le 0 -or $protected.Contains($id)) { continue }
    if ($p.CreationDate.ToUniversalTime() -lt $selfCreated) { continue }

    $matched = $false
    if (-not [string]::IsNullOrEmpty($p.ExecutablePath) -and $workPrefixes.Count -gt 0) {
      $exeNorm = $p.ExecutablePath.Replace('/', '\')
      if ($exeNorm.StartsWith('\\?\')) { $exeNorm = $exeNorm.Substring(4) }
      foreach ($prefix in $workPrefixes) {
        if ($exeNorm.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
          $matched = $true
          break
        }
      }
    }
    if (-not $matched -and -not [string]::IsNullOrEmpty($p.CommandLine)) {
      $cmdNorm = $p.CommandLine.Replace('/', '\').Replace('\\?\', '')
      foreach ($re in $workRegexes) {
        if ($re.IsMatch($cmdNorm)) {
          $matched = $true
          break
        }
      }
      if (-not $matched -and $null -ne $appIdRe -and $appIdRe.IsMatch($p.CommandLine)) {
        $matched = $true
      }
    }
    if ($matched -and $targets.Add($id)) {
      $queue.Enqueue($id)
    }
  }

  # Compute transitive descendant closure without traversing through the sweeper itself.
  $visited = [System.Collections.Generic.HashSet[int]]::new()
  while ($queue.Count -gt 0) {
    $cur = $queue.Dequeue()
    if ($cur -eq $PID -or -not $visited.Add($cur)) { continue }
    $children = $null
    if (-not $byParent.TryGetValue($cur, [ref]$children)) { continue }
    foreach ($childId in $children) {
      if ($childId -eq $PID -or $protected.Contains($childId)) { continue }
      $cp = $null
      if (-not $byId.TryGetValue($childId, [ref]$cp) -or $null -eq $cp.CreationDate) { continue }
      if ($cp.CreationDate.ToUniversalTime() -lt $selfCreated) { continue }
      # Never terminate the runner's own console host while it is still finishing teardown.
      if ($cur -eq $selfPid -and -not [string]::IsNullOrEmpty($cp.Name)) {
        $lowerName = $cp.Name.ToLowerInvariant()
        if ($lowerName -eq 'conhost.exe' -or $lowerName -eq 'openconsole.exe') { continue }
      }
      if ($targets.Add($childId)) {
        $queue.Enqueue($childId)
      }
    }
  }

  if ($targets.Count -eq 0) { break }

  $targetArr = New-Object int[] $targets.Count
  $targets.CopyTo($targetArr)
  foreach ($id in $targetArr) {
    # Retain discovered PIDs as roots so grandchildren stay reachable if a parent exits first.
    [void]$roots.Add($id)
    Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
  }

  $remainingMs = $timeoutMs - $sw.ElapsedMilliseconds
  if ($remainingMs -le 0) { break }
  $waitSec = [Math]::Max(1, [int][Math]::Ceiling($remainingMs / 1000.0))
  Wait-Process -Id $targetArr -Timeout $waitSec -ErrorAction SilentlyContinue
  if ($sw.ElapsedMilliseconds -lt $timeoutMs) {
    Start-Sleep -Milliseconds 25
  }
}
`

let cachedWinSweepEncoded: string | null = null

function encodedWinSweepScript(): string {
  if (!cachedWinSweepEncoded) {
    cachedWinSweepEncoded = Buffer.from(WIN_SWEEP_SCRIPT, "utf16le").toString("base64")
  }
  return cachedWinSweepEncoded
}

/**
 * Normalizes a Windows directory path for isolated process-sweep matching, returning `null` for
 * empty, relative, drive-root, or single-segment top-level directories.
 */
export function normalizeWinWorkDir(dir: string): string | null {
  const trimmed = dir.trim()
  if (!trimmed) return null
  const norm = trimmed.replace(/^\\\\\?\\/, "").replace(/\//g, "\\").replace(/\\+$/, "")
  if (!/^(?:[A-Za-z]:\\|\\\\[^\\]+\\[^\\]+\\)/.test(norm)) return null
  const parts = norm.split("\\").filter(Boolean)
  if (parts.length < 3) return null
  return norm
}

function waitForPidExitWin32(pid: number, timeoutMs: number): void {
  const deadline = performance.now() + timeoutMs
  for (;;) {
    try {
      process.kill(pid, 0)
    } catch {
      // `ESRCH` (already exited) or `EPERM` (inaccessible, e.g. system or recycled PID).
      return
    }
    if (performance.now() >= deadline) return
    Bun.sleepSync(WIN_KILL_POLL_MS)
  }
}

/**
 * Sweeps lingering Windows processes belonging to a single isolated benchmark run: orphaned
 * descendants of `{selfPid, ...seedPids}` and processes whose `ExecutablePath` or `CommandLine`
 * references `work` (or `appId`), restricted to processes created at or after `selfPid`.
 *
 * Uses a single bounded `Win32_Process` PowerShell loop with all parameters passed through
 * environment variables (never interpolated into PowerShell syntax). No-op on POSIX.
 */
export function sweepWindowsRunProcesses(options: WindowsSweepOptions): void {
  if (process.platform !== "win32") return
  const selfPid = options.selfPid ?? process.pid
  if (!Number.isInteger(selfPid) || selfPid <= 0) return

  const budgetMs = Math.max(
    100,
    Math.min(30_000, Math.round(Number.isFinite(options.timeoutMs) ? (options.timeoutMs as number) : WIN_SWEEP_TIMEOUT_MS)),
  )

  const rawResolved = options.work.trim() ? resolve(options.work) : ""
  let canonResolved = rawResolved
  if (rawResolved) {
    try {
      canonResolved = realpathSync.native(rawResolved)
    } catch {
      // Directory may already be gone or unavailable; fall back to `resolve`.
    }
  }
  const canonWork = normalizeWinWorkDir(canonResolved)
  const rawWork = normalizeWinWorkDir(rawResolved)

  const collectPids = (items?: Iterable<number>): string => {
    if (!items) return ""
    const out = new Set<number>()
    for (const pid of items) {
      if (Number.isInteger(pid) && pid > 0) out.add(pid)
    }
    return [...out].join(",")
  }

  const env: Record<string, string> = {}
  for (const [key, value] of Object.entries(process.env)) {
    if (value === undefined) continue
    if (key.toUpperCase().startsWith("OPENCODE_SWEEP_")) continue
    env[key] = value
  }
  env.OPENCODE_SWEEP_SELF_PID = String(selfPid)
  env.OPENCODE_SWEEP_SEED_PIDS = collectPids(options.seedPids)
  env.OPENCODE_SWEEP_EXITED_PIDS = collectPids(options.exitedSeedPids)
  env.OPENCODE_SWEEP_TIMEOUT_MS = String(budgetMs)
  if (canonWork) env.OPENCODE_SWEEP_WORK = canonWork
  if (rawWork && (!canonWork || rawWork.toLowerCase() !== canonWork.toLowerCase())) {
    env.OPENCODE_SWEEP_WORK_RAW = rawWork
  }
  if (options.appId) env.OPENCODE_SWEEP_APP_ID = options.appId

  const args = ["-NoProfile", "-NonInteractive", "-EncodedCommand", encodedWinSweepScript()]
  const spawnOpts = {
    env,
    stdin: "ignore" as const,
    stdout: "ignore" as const,
    stderr: "ignore" as const,
    windowsHide: true,
    timeout: budgetMs + 5_000,
  }

  const preferred = Bun.which("pwsh")
  if (preferred) {
    const started = performance.now()
    try {
      const res = Bun.spawnSync([preferred, ...args], spawnOpts)
      if (res.exitCode === 0 || (res.exitCode === null && performance.now() - started >= budgetMs)) return
    } catch {
      // Fall back to inbox Windows PowerShell.
    }
  }
  try {
    Bun.spawnSync(["powershell.exe", ...args], spawnOpts)
  } catch {
    // Best-effort teardown; never mask caller error.
  }
}

/** Terminates a process and its descendants on Windows (`taskkill /T`) or POSIX (process group). */
export function killPidTree(pid: number, timeoutMs = WIN_KILL_TIMEOUT_MS): void {
  if (!Number.isInteger(pid) || pid <= 0 || pid === process.pid) return
  if (process.platform === "win32") {
    const budgetMs = Math.max(0, Number.isFinite(timeoutMs) ? timeoutMs : WIN_KILL_TIMEOUT_MS)
    try {
      Bun.spawnSync(["taskkill", "/PID", String(pid), "/T", "/F"], {
        stdin: "ignore",
        stdout: "ignore",
        stderr: "ignore",
        windowsHide: true,
        timeout: Math.max(budgetMs, 1_000),
      })
    } catch {
      // Fall through to exit polling / caller-level sweep if `taskkill` fails to spawn.
    }
    // `taskkill /F` calls asynchronous `TerminateProcess`; wait for exit rundown before returning.
    waitForPidExitWin32(pid, budgetMs)
    return
  }
  const signal = (sig: NodeJS.Signals): boolean => {
    try {
      process.kill(-pid, sig)
      return true
    } catch {
      try {
        process.kill(pid, sig)
        return true
      } catch {
        return false
      }
    }
  }
  if (!signal("SIGTERM")) return
  for (let i = 0; i < 20; i++) {
    try {
      process.kill(pid, 0)
      Bun.sleepSync(50)
    } catch {
      return
    }
  }
  signal("SIGKILL")
}

/** Removes a directory tree with brief retries for transient Windows handle release delays. */
export function rmWithRetry(dir: string, attempts = 25, delayMs = 120): void {
  for (let i = 0; i < attempts; i++) {
    try {
      rmSync(dir, { recursive: true, force: true })
      return
    } catch {
      Bun.sleepSync(delayMs)
    }
  }
}

/** Quotes one CLI argument for `ctx.exec(...)` on Windows or POSIX shells. */
export function quoteArg(arg: string): string {
  if (/^[A-Za-z0-9_./:=+-]+$/.test(arg)) return arg
  if (process.platform === "win32") return `"${arg.replace(/"/g, '\\"')}"`
  return `'${arg.replace(/'/g, "'\\''")}'`
}

/** Parses `launch-mark <name> <ns> at=<epoch_ms>` lines emitted by `--launch-marks`. */
export function parseLaunchMarks(text: string): Map<string, LaunchMark> {
  const marks = new Map<string, LaunchMark>()
  const re = /launch-mark\s+([A-Za-z0-9._-]+)\s+(\d+)\s+at=(\d+(?:\.\d+)?)/g
  for (const match of text.matchAll(re)) {
    const name = match[1]
    const nsSinceCreate = Number(match[2])
    const epochMs = Number(match[3])
    if (!name || !Number.isFinite(nsSinceCreate) || !Number.isFinite(epochMs)) continue
    marks.set(name, { name, nsSinceCreate, epochMs })
  }
  return marks
}

/** Returns the first `launch-marks.log` or `--launch-trace` paths found under `home`. */
export function findLaunchMarksLog(home: string): string | null {
  const candidates = [
    join(home, "logs", "launch-marks.log"),
    join(home, "xdg", "state", "co.anomaly.opencode", "logs", "launch-marks.log"),
  ]
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate
  }
  return findFileRecursive(home, "launch-marks.log", 5)
}

function shouldUnsetEnv(key: string): boolean {
  const upper = key.toUpperCase()
  if (upper === "__COMPAT_LAYER") return true
  return ISOLATED_UNSET_PREFIXES.some((prefix) => upper.startsWith(prefix))
}

function findExecutableInDir(dir: string): string | null {
  if (!existsSync(dir)) return null
  const entries = readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))
  // On case-insensitive NTFS, omit `OpenCode.exe` so it cannot match the `opencode.exe` CLI shim.
  const candidates = process.platform === "win32"
    ? ["opencode-desktop.exe", "OpenCode Dev.exe"]
    : ["opencode-desktop", "OpenCode", "OpenCode Dev"]

  for (const name of candidates) {
    const full = join(dir, name)
    if (existsSync(full) && statSync(full).isFile()) return full
  }

  for (const entry of entries) {
    if (entry.isDirectory() && entry.name.endsWith(".app")) {
      return resolveMacBundle(join(dir, entry.name)).exe
    }
  }

  if (process.platform === "win32") {
    const fallback = entries.find((e) => {
      if (!e.isFile() || !/\.exe$/i.test(e.name)) return false
      const lower = e.name.toLowerCase()
      if (EXCLUDED_WIN_BINARIES.has(lower)) return false
      if (lower.startsWith("opencode-update-helper") || lower.startsWith("rune-update-helper")) return false
      if (lower.includes("setup") || lower.includes("uninstall")) return false
      return true
    })
    if (fallback) return join(dir, fallback.name)
  }

  return null
}

function resolveMacBundle(bundleDir: string): ResolvedApp {
  const macosDir = join(bundleDir, "Contents", "MacOS")
  if (!existsSync(macosDir)) throw new Error(`macOS app bundle missing Contents/MacOS: ${bundleDir}`)

  for (const name of PREFERRED_MAC_BINARIES) {
    const full = join(macosDir, name)
    if (existsSync(full) && statSync(full).isFile()) {
      return { exe: full, appBundle: bundleDir, dir: bundleDir }
    }
  }

  const entries = readdirSync(macosDir, { withFileTypes: true })
    .filter((e) => e.isFile() && !EXCLUDED_MAC_BINARIES.has(e.name))
    .sort((a, b) => a.name.localeCompare(b.name))
  const first = entries[0]
  if (!first) throw new Error(`no desktop executable found in ${macosDir}`)
  return { exe: join(macosDir, first.name), appBundle: bundleDir, dir: bundleDir }
}

function enclosingAppBundle(filePath: string): string | null {
  const macos = dirname(filePath)
  const contents = dirname(macos)
  const bundle = dirname(contents)
  if (basename(macos) === "MacOS" && basename(contents) === "Contents" && basename(bundle).endsWith(".app")) {
    return bundle
  }
  return null
}

export function findFileRecursive(dir: string, targetName: string, depth: number): string | null {
  if (depth < 0 || !existsSync(dir)) return null
  const entries = readdirSync(dir, { withFileTypes: true })
  for (const entry of entries) {
    const full = join(dir, entry.name)
    if (entry.isFile() && entry.name === targetName) return full
  }
  for (const entry of entries) {
    if (!entry.isDirectory()) continue
    const found = findFileRecursive(join(dir, entry.name), targetName, depth - 1)
    if (found) return found
  }
  return null
}
