// Shared helpers for resolving variant executables, preparing isolated homes matching
// `packages/desktop/strobe.json`, quoting CLI arguments, and reading `--launch-marks` output.
import { existsSync, mkdirSync, readdirSync, rmSync, statSync } from "node:fs"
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

/** Terminates a process and its descendants on Windows (`taskkill /T`) or POSIX (process group). */
export function killPidTree(pid: number): void {
  if (!Number.isInteger(pid) || pid <= 0) return
  if (process.platform === "win32") {
    Bun.spawnSync(["taskkill", "/PID", String(pid), "/T", "/F"], {
      stdout: "ignore",
      stderr: "ignore",
      windowsHide: true,
    })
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
