// Cross-platform (Windows and macOS) update-restart benchmark runner invoked by
// `perf/update-restart.bench.ts` via Strobe's `cli()` target.
//
// Why `cli()` instead of `native()`: during an update, the old process exits and the supervisor
// spawns a brand-new process, which would trigger Strobe's `RunIncomplete` on `native()`.
import { createHash } from "node:crypto"
import {
  closeSync,
  copyFileSync,
  cpSync,
  existsSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  readSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs"
import { tmpdir } from "node:os"
import { basename, dirname, join, relative, resolve } from "node:path"

import { parseApplyLog, parseUpdateTiming } from "./update-timing"
import {
  buildIsolatedEnv,
  findCompanionDll,
  findFileRecursive,
  findLaunchMarksLog,
  killPidTree,
  parseLaunchMarks,
  resolveAppExecutable,
  rmWithRetry,
} from "./variant"

type Mode = "helper-swap" | "full-click"

function flagValue(name: string, fallback?: string): string {
  const idx = process.argv.indexOf(name)
  const val = idx >= 0 ? process.argv[idx + 1] : undefined
  if (val) return val
  if (fallback !== undefined) return fallback
  throw new Error(`missing required flag ${name}`)
}

function nowEpochUs(): number {
  return Math.round((performance.timeOrigin + performance.now()) * 1000)
}

function sha256File(filePath: string): string {
  const hasher = createHash("sha256")
  const buf = new Uint8Array(1024 * 1024)
  const fd = openSync(filePath, "r")
  try {
    for (;;) {
      const n = readSync(fd, buf, 0, buf.length, null)
      if (n === 0) break
      hasher.update(n === buf.length ? buf : buf.subarray(0, n))
    }
  } finally {
    closeSync(fd)
  }
  return hasher.digest("hex")
}

function linkOrCopy(src: string, dst: string): void {
  try {
    linkSync(src, dst)
  } catch {
    copyFileSync(src, dst)
  }
}

function copyMacBundle(src: string, dst: string): void {
  // Prefer APFS copy-on-write clone preserving permissions, timestamps, and xattrs.
  const cloned = Bun.spawnSync(["cp", "-pRc", src, dst], { stdout: "ignore", stderr: "ignore" })
  if (cloned.exitCode === 0) return
  rmSync(dst, { recursive: true, force: true })
  const copied = Bun.spawnSync(["ditto", src, dst], { stdout: "ignore", stderr: "pipe" })
  if (copied.exitCode === 0) return
  rmSync(dst, { recursive: true, force: true })
  const err = new TextDecoder().decode(copied.stderr).trim()
  throw new Error(`failed to copy macOS bundle ${src} -> ${dst}: ${err || `ditto exited ${copied.exitCode}`}`)
}

interface MarksResult {
  launchMarksLog: string | null
  launchTraceJsonl: string | null
  hasFirstFrame: boolean
  hasInputReady: boolean
}

function checkMarks(marksLog: string | null, traceJsonl: string | null): { hasFirstFrame: boolean; hasInputReady: boolean } {
  const parsed = marksLog ? parseLaunchMarks(marksLog) : new Map()
  const trace = traceJsonl ?? ""
  return {
    hasFirstFrame: parsed.has("frame.first.presented") || trace.includes('"frame.first.presented"'),
    hasInputReady: parsed.has("input.ready") || trace.includes('"input.ready"'),
  }
}

async function waitForMarks(args: {
  home: string
  tracePath: string
  timeoutMs: number
}): Promise<MarksResult> {
  const deadline = Date.now() + args.timeoutMs
  let lastMarks: string | null = null
  let lastTrace: string | null = null

  while (Date.now() < deadline) {
    if (existsSync(args.tracePath)) lastTrace = readFileSync(args.tracePath, "utf8")
    const logPath = findLaunchMarksLog(args.home)
    if (logPath && existsSync(logPath)) lastMarks = readFileSync(logPath, "utf8")
    const seen = checkMarks(lastMarks, lastTrace)
    if (seen.hasFirstFrame && seen.hasInputReady) {
      return { launchMarksLog: lastMarks, launchTraceJsonl: lastTrace, ...seen }
    }
    await Bun.sleep(40)
  }

  if (existsSync(args.tracePath)) lastTrace = readFileSync(args.tracePath, "utf8")
  const logPath = findLaunchMarksLog(args.home)
  if (logPath && existsSync(logPath)) lastMarks = readFileSync(logPath, "utf8")
  return { launchMarksLog: lastMarks, launchTraceJsonl: lastTrace, ...checkMarks(lastMarks, lastTrace) }
}

async function main(): Promise<void> {
  if (process.platform !== "win32" && process.platform !== "darwin") {
    throw new Error(`update-restart benchmark supports Windows and macOS only (got ${process.platform})`)
  }

  const resolved = resolveAppExecutable(flagValue("--exe"))
  const fixture = resolve(flagValue("--fixture"))
  const scenario = flagValue("--scenario", "same_vol")
  const modeRaw = flagValue("--mode", process.env.OPENCODE_UPDATE_CLICK_MODE === "1" ? "full-click" : "helper-swap")
  const mode: Mode = modeRaw === "full-click" ? "full-click" : "helper-swap"
  const timeoutMs = Number(flagValue("--timeout-ms", "60000"))

  if (scenario !== "same_vol") {
    throw new Error(`unsupported update-restart scenario "${scenario}" (expected "same_vol")`)
  }
  if (!existsSync(fixture)) throw new Error(`fixture not found: ${fixture}`)

  const scratchParent = process.env.OPENCODE_UPDATE_BENCH_DIR ?? tmpdir()
  mkdirSync(scratchParent, { recursive: true })
  const work = mkdtempSync(join(scratchParent, "opencode-upd-bench-"))
  const home = join(work, "home")
  const updates = join(work, "updates")
  const tracePath = join(work, "relaunch-trace.jsonl")
  mkdirSync(updates, { recursive: true })

  const dllSrc = findCompanionDll(resolved.exe)
  const dllBytes = dllSrc ? statSync(dllSrc).size : 0
  const spawnedPids = new Set<number>()
  let dummyProc: ReturnType<typeof Bun.spawn> | null = null
  let helperProc: ReturnType<typeof Bun.spawn> | null = null

  try {
    const baseEnv = buildIsolatedEnv(home, {
      OPENCODE_RUNE_OTEL: "0",
      OPENCODE_RUNE_HOLD_UPDATER_DORMANT: "1",
      RUNE_PERF_WARN: "0",
    })
    const relaunchArgs = [
      "--fixture", fixture,
      "--scene", "session",
      "--launch-marks",
      "--launch-trace", tracePath,
      "--launch-trace-quit", "2000",
      `--app-id=opencode.perf.update.${process.pid}`,
    ]

    if (mode === "full-click") {
      await runFullClick({
        resolved,
        dllSrc,
        dllBytes,
        work,
        home,
        updates,
        tracePath,
        baseEnv,
        relaunchArgs,
        timeoutMs,
        spawnedPids,
      })
      return
    }

    const sha256 = sha256File(resolved.exe)
    const version = "99.0.0-bench"
    let helperExe: string
    let helperArgs: string[]
    let helperCwd: string
    const helperEnv: Record<string, string> = { ...baseEnv }

    // Fast dummy parent PID so the real `--wait <pid>` exit wait executes.
    dummyProc = Bun.spawn([process.execPath, "-e", "setTimeout(() => {}, 50)"], {
      stdin: "ignore",
      stdout: "ignore",
      stderr: "ignore",
      windowsHide: true,
    })
    const waitPid = dummyProc.pid

    if (process.platform === "win32") {
      const root = join(work, "root")
      const staged = join(work, "staged")
      mkdirSync(root, { recursive: true })
      mkdirSync(staged, { recursive: true })
      const exeName = basename(resolved.exe)
      copyFileSync(resolved.exe, join(root, exeName))
      copyFileSync(resolved.exe, join(staged, exeName))
      if (dllSrc) {
        const dllName = basename(dllSrc)
        copyFileSync(dllSrc, join(root, dllName))
        copyFileSync(dllSrc, join(staged, dllName))
        helperEnv.RUNE_UPDATE_COMPANION_DLL = dllName
      }
      const i18nSrc = join(dirname(resolved.exe), "i18n")
      if (existsSync(i18nSrc)) {
        cpSync(i18nSrc, join(root, "i18n"), { recursive: true })
        cpSync(i18nSrc, join(staged, "i18n"), { recursive: true })
      }
      const artifact = process.arch === "arm64" ? "windows-arm64" : "windows-x64"
      const receipt = JSON.stringify({
        app: "OpenCode Dev",
        artifact,
        channel: "dev",
        method: "direct",
        root,
      })
      writeFileSync(join(root, "install.json"), receipt)
      writeFileSync(join(staged, "install.json"), receipt)

      helperExe = join(updates, `opencode-update-helper-${process.pid}.exe`)
      linkOrCopy(join(staged, exeName), helperExe)
      if (dllSrc) {
        linkOrCopy(join(staged, basename(dllSrc)), helperExe.replace(/\.exe$/i, ".dll"))
      }
      helperArgs = [
        "--apply-update",
        "--wait", String(waitPid),
        "--root", root,
        "--staged", staged,
        "--exe", exeName,
        "--version", version,
        "--sha256", sha256,
        "--updates", updates,
        "--cwd", root,
        "--relaunch",
        "--",
        ...relaunchArgs,
      ]
      helperCwd = updates
    } else {
      const bundle = resolved.appBundle
      if (!bundle) {
        throw new Error(`macOS update-restart requires a .app bundle (got ${resolved.exe})`)
      }
      const appName = basename(bundle)
      const rootDir = join(work, "root")
      const readyDir = join(work, "ready")
      mkdirSync(rootDir, { recursive: true })
      mkdirSync(readyDir, { recursive: true })
      const destApp = join(rootDir, appName)
      const stagedApp = join(readyDir, appName)
      copyMacBundle(bundle, destApp)
      copyMacBundle(bundle, stagedApp)

      const exeRel = relative(bundle, resolved.exe)
      helperExe = join(stagedApp, exeRel)
      helperArgs = [
        "--apply-update",
        "--wait", String(waitPid),
        "--dest", destApp,
        "--staged", stagedApp,
        "--ready-dir", readyDir,
        "--exe-rel", exeRel,
        "--version", version,
        "--sha256", sha256,
        "--updates", updates,
        "--relaunch",
        "--no-activate",
        "--",
        ...relaunchArgs,
      ]
      helperCwd = "/"
    }

    const clickEpochUs = nowEpochUs()
    helperEnv.RUNE_UPDATE_CLICK_EPOCH_US = String(clickEpochUs)
    const startedMs = performance.now()

    const spawnedHelper = Bun.spawn([helperExe, ...helperArgs], {
      cwd: helperCwd,
      env: helperEnv,
      stdin: "ignore",
      stdout: "ignore",
      stderr: "pipe",
      windowsHide: true,
    })
    helperProc = spawnedHelper

    const timer = setTimeout(() => {
      killPidTree(spawnedHelper.pid)
    }, timeoutMs)
    const [helperExit, helperStderr] = await Promise.all([
      spawnedHelper.exited,
      new Response(spawnedHelper.stderr).text().catch(() => ""),
    ])
    clearTimeout(timer)
    const helperElapsedMs = performance.now() - startedMs
    helperProc = null

    await dummyProc.exited.catch(() => {})
    dummyProc = null

    const applyLogPath = join(updates, "apply.log")
    const applyTimingPath = join(updates, "apply-timing.json")
    const applyLog = existsSync(applyLogPath) ? readFileSync(applyLogPath, "utf8") : null
    const applyTimingJson = existsSync(applyTimingPath) ? readFileSync(applyTimingPath, "utf8") : null

    if (applyLog) {
      const parsedPid = parseApplyLog(applyLog).childPid
      if (parsedPid) spawnedPids.add(parsedPid)
    }

    if (helperExit !== 0) {
      const tail = helperStderr.trim().slice(-1000)
      throw new Error(`--apply-update helper exited with code ${helperExit}${tail ? `\n${tail}` : ""}${applyLog ? `\n${applyLog}` : ""}`)
    }

    const markTimeoutMs = Math.min(timeoutMs, 30_000)
    const { launchMarksLog, launchTraceJsonl, hasFirstFrame, hasInputReady } = await waitForMarks({
      home,
      tracePath,
      timeoutMs: markTimeoutMs,
    })

    // Refresh `apply.log` / `apply-timing.json` after launch marks settle in case the supervisor
    // flushed late.
    const finalApplyLog = existsSync(applyLogPath) ? readFileSync(applyLogPath, "utf8") : applyLog
    const finalApplyTiming = existsSync(applyTimingPath) ? readFileSync(applyTimingPath, "utf8") : applyTimingJson
    if (finalApplyLog) {
      const parsedPid = parseApplyLog(finalApplyLog).childPid
      if (parsedPid) spawnedPids.add(parsedPid)
    }

    const metrics = parseUpdateTiming({
      applyTimingJson: finalApplyTiming,
      applyLog: finalApplyLog,
      launchMarksLog,
      launchTraceJsonl,
      clickEpochUs,
      helperElapsedMs,
      dllBytes,
      platform: process.platform,
    })
    if (metrics.childPid) spawnedPids.add(metrics.childPid)

    if (!hasFirstFrame || !hasInputReady || !metrics.hasLaunchMarks) {
      const missing = [
        !hasFirstFrame ? "frame.first.presented" : null,
        !hasInputReady ? "input.ready" : null,
      ].filter(Boolean)
      const tail = (finalApplyLog ?? "").trim().slice(-1000)
      throw new Error(
        `timed out after ${markTimeoutMs} ms waiting for replacement launch mark(s): ${missing.join(", ")}${tail ? `\n${tail}` : ""}`,
      )
    }

    emitMetrics(metrics)
  } finally {
    if (dummyProc) {
      dummyProc.kill()
      await dummyProc.exited.catch(() => {})
    }
    if (helperProc) {
      killPidTree(helperProc.pid)
      await helperProc.exited.catch(() => {})
    }
    for (const pid of spawnedPids) killPidTree(pid)
    rmWithRetry(work, 30, 150)
  }
}

async function runFullClick(args: {
  resolved: ReturnType<typeof resolveAppExecutable>
  dllSrc: string | null
  dllBytes: number
  work: string
  home: string
  updates: string
  tracePath: string
  baseEnv: Record<string, string>
  relaunchArgs: string[]
  timeoutMs: number
  spawnedPids: Set<number>
}): Promise<void> {
  const triggerScript = process.env.OPENCODE_UPDATE_CLICK_SCRIPT
  const feedUrl = process.env.OPENCODE_UPDATE_FEED_URL ?? process.env.OPENCODE_RUNE_UPDATE_FEED
  const stagedDir = process.env.OPENCODE_UPDATE_STAGED_DIR
  if (!triggerScript || !existsSync(triggerScript)) {
    throw new Error(
      "full-click mode requires OPENCODE_UPDATE_CLICK_SCRIPT pointing to a window script that triggers the staged update restart (use --mode helper-swap otherwise)",
    )
  }
  if (!feedUrl && (!stagedDir || !existsSync(stagedDir))) {
    throw new Error(
      "full-click mode requires OPENCODE_UPDATE_FEED_URL (or OPENCODE_RUNE_UPDATE_FEED) or an existing OPENCODE_UPDATE_STAGED_DIR so a signed update is actually staged (use --mode helper-swap otherwise)",
    )
  }

  const root = join(args.work, "root")
  mkdirSync(root, { recursive: true })
  let launchExe: string
  if (process.platform === "win32") {
    const exeName = basename(args.resolved.exe)
    launchExe = join(root, exeName)
    copyFileSync(args.resolved.exe, launchExe)
    if (args.dllSrc) copyFileSync(args.dllSrc, join(root, basename(args.dllSrc)))
  } else {
    const bundle = args.resolved.appBundle
    if (!bundle) throw new Error(`macOS full-click mode requires a .app bundle (got ${args.resolved.exe})`)
    const destApp = join(root, basename(bundle))
    copyMacBundle(bundle, destApp)
    launchExe = join(destApp, relative(bundle, args.resolved.exe))
  }

  const clickEpochUs = nowEpochUs()
  const env: Record<string, string> = {
    ...args.baseEnv,
    // Allow updater inside scratch `RUNE_DIRS_ROOT` (`features/updater/src/host.rs`).
    OPENCODE_RUNE_ALLOW_HARNESS_UPDATES: "1",
    ...(feedUrl ? { OPENCODE_RUNE_UPDATE_FEED: feedUrl } : {}),
    RUNE_UPDATE_CLICK_EPOCH_US: String(clickEpochUs),
  }
  // `plugin-dormancy` checks variable presence (`var_os(...).is_some()`), so delete rather than set "0".
  delete env.OPENCODE_RUNE_HOLD_UPDATER_DORMANT
  const startedMs = performance.now()
  const proc = Bun.spawn([launchExe, "--window-script", triggerScript, ...args.relaunchArgs], {
    cwd: dirname(launchExe),
    env,
    stdin: "ignore",
    stdout: "ignore",
    stderr: "ignore",
    windowsHide: true,
  })
  args.spawnedPids.add(proc.pid)

  let timedOut = false
  const timer = setTimeout(() => {
    timedOut = true
    killPidTree(proc.pid)
  }, args.timeoutMs)
  await proc.exited
  clearTimeout(timer)
  const elapsedMs = performance.now() - startedMs
  if (timedOut) throw new Error(`full-click parent app did not exit within ${args.timeoutMs} ms`)

  const markTimeoutMs = Math.min(args.timeoutMs, 30_000)
  const { launchMarksLog, launchTraceJsonl, hasFirstFrame, hasInputReady } = await waitForMarks({
    home: args.home,
    tracePath: args.tracePath,
    timeoutMs: markTimeoutMs,
  })
  const applyLogPath = existsSync(join(args.updates, "apply.log"))
    ? join(args.updates, "apply.log")
    : findFileRecursive(args.home, "apply.log", 6)
  const applyTimingPath = existsSync(join(args.updates, "apply-timing.json"))
    ? join(args.updates, "apply-timing.json")
    : findFileRecursive(args.home, "apply-timing.json", 6)
  const applyLog = applyLogPath ? readFileSync(applyLogPath, "utf8") : null
  const applyTimingJson = applyTimingPath ? readFileSync(applyTimingPath, "utf8") : null
  if (applyLog) {
    const pid = parseApplyLog(applyLog).childPid
    if (pid) args.spawnedPids.add(pid)
  }

  const metrics = parseUpdateTiming({
    applyTimingJson,
    applyLog,
    launchMarksLog,
    launchTraceJsonl,
    clickEpochUs,
    helperElapsedMs: elapsedMs,
    dllBytes: args.dllBytes,
    platform: process.platform,
  })
  if (metrics.childPid) args.spawnedPids.add(metrics.childPid)

  if (!hasFirstFrame || !hasInputReady || !metrics.hasLaunchMarks) {
    const missing = [
      !hasFirstFrame ? "frame.first.presented" : null,
      !hasInputReady ? "input.ready" : null,
    ].filter(Boolean)
    throw new Error(`full-click timed out after ${markTimeoutMs} ms waiting for: ${missing.join(", ")}`)
  }

  emitMetrics(metrics)
}

function emitMetrics(m: ReturnType<typeof parseUpdateTiming>): void {
  console.log(`strobe:metric update.total_input_ready_ms=${m.totalInputReadyMs}`)
  console.log(`strobe:metric update.total_first_frame_ms=${m.totalFirstFrameMs}`)
  console.log(`strobe:metric update.verify_ms=${m.verifyMs}`)
  console.log(`strobe:metric update.helper_age_ms=${m.helperAgeMs}`)
  console.log(`strobe:metric update.exit_ms=${m.exitMs}`)
  console.log(`strobe:metric update.ident_ms=${m.identMs}`)
  console.log(`strobe:metric update.place_ms=${m.placeMs}`)
  console.log(`strobe:metric update.spawn_ms=${m.spawnMs}`)
  console.log(`strobe:metric update.ready_ms=${m.readyMs}`)
  console.log(`strobe:metric update.full_dll_hashes=${m.fullDllHashes}`)
  console.log(`strobe:metric update.dll_bytes=${m.dllBytes}`)
}

await main()
