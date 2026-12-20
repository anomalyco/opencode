// Runs one deterministic `--script` JSON file against the desktop binary in an isolated temp home
// with `RUNE_FRAME_LOG` enabled, then emits `strobe:metric` lines when `frame-profile` populated it.
import { existsSync, mkdtempSync, readFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"

import { summarizeFrameLog } from "./frame-log"
import { buildIsolatedEnv, killPidTree, resolveAppExecutable, rmWithRetry } from "./variant"

function flagValue(name: string, fallback?: string): string {
  const idx = process.argv.indexOf(name)
  const val = idx >= 0 ? process.argv[idx + 1] : undefined
  if (val) return val
  if (fallback !== undefined) return fallback
  throw new Error(`missing required flag ${name}`)
}

async function main(): Promise<void> {
  const exe = resolveAppExecutable(flagValue("--exe")).exe
  const script = resolve(flagValue("--script"))
  const fixture = resolve(flagValue("--fixture"))
  const frames = flagValue("--frames")
  const fps = flagValue("--fps", "120")
  const size = flagValue("--size", "1280x820")
  const scale = flagValue("--scale", "1.25")
  const theme = flagValue("--theme", "dark")
  const scene = flagValue("--scene", "session")
  const tabLayout = flagValue("--tab-layout", "")
  const timeoutMs = Number(flagValue("--timeout-ms", "120000"))

  if (!existsSync(script)) throw new Error(`script not found: ${script}`)
  if (!existsSync(fixture)) throw new Error(`fixture not found: ${fixture}`)

  const work = mkdtempSync(join(tmpdir(), "opencode-script-bench-"))
  const home = join(work, "home")
  const frameLogPath = join(work, "frames.jsonl")
  const snapPath = join(work, "snap.png")
  let child: ReturnType<typeof Bun.spawn> | null = null

  try {
    const env = buildIsolatedEnv(home, {
      RUNE_FRAME_LOG: frameLogPath,
      OPENCODE_RUNE_OTEL: "0",
      OPENCODE_RUNE_HOLD_UPDATER_DORMANT: "1",
      RUNE_PERF_WARN: "0",
    })
    const args = [
      "--fixture", fixture,
      "--scene", scene,
      "--script", script,
      "--pointer",
      "--size", size,
      "--scale", scale,
      "--theme", theme,
      "--frames", frames,
      "--fps", fps,
      "--snap", snapPath,
      ...(tabLayout ? ["--tab-layout", tabLayout] : []),
    ]

    const spawned = Bun.spawn([exe, ...args], {
      cwd: dirname(exe),
      env,
      stdin: "ignore",
      stdout: "ignore",
      stderr: "pipe",
      windowsHide: true,
      detached: process.platform !== "win32",
    })
    child = spawned

    let timedOut = false
    const timer = setTimeout(() => {
      timedOut = true
      killPidTree(spawned.pid)
    }, timeoutMs)
    const stderrPromise = new Response(spawned.stderr).text().catch(() => "")
    const exitCode = await spawned.exited
    clearTimeout(timer)
    child = null
    // Reap any lingering grandchildren before awaiting stderr so an inherited pipe cannot hang.
    killPidTree(spawned.pid)
    const stderrText = await stderrPromise

    if (timedOut) {
      throw new Error(`desktop headless run timed out after ${timeoutMs} ms for ${script}`)
    }
    if (exitCode !== 0) {
      const tail = stderrText.trim().slice(-1000)
      throw new Error(`desktop headless run exited with code ${exitCode} for ${script}${tail ? `\n${tail}` : ""}`)
    }

    if (!existsSync(frameLogPath)) {
      console.error("note: RUNE_FRAME_LOG was not written (build does not enable --features frame-profile)")
      return
    }

    const summary = summarizeFrameLog(readFileSync(frameLogPath, "utf8"))
    if (!summary) {
      console.error("note: RUNE_FRAME_LOG was empty (build does not enable --features frame-profile)")
      return
    }

    console.log(`strobe:metric frame_p50_ms=${summary.frameP50Ms}`)
    console.log(`strobe:metric frame_p95_ms=${summary.frameP95Ms}`)
    console.log(`strobe:metric frame_p99_ms=${summary.frameP99Ms}`)
    console.log(`strobe:metric frame_max_ms=${summary.frameMaxMs}`)
    console.log(`strobe:metric input_frame_max_ms=${summary.inputFrameMaxMs}`)
    console.log(`strobe:metric paint_cpu_ms=${summary.paintCpuMs}`)
    console.log(`strobe:metric encode_ms=${summary.encodeMs}`)
    console.log(`strobe:metric commit_cpu_ms=${summary.commitCpuMs}`)
    console.log(`strobe:metric text_cpu_ms=${summary.textCpuMs}`)
    console.log(`strobe:metric view_cpu_ms=${summary.viewCpuMs}`)
    console.log(`strobe:metric alloc_per_frame=${summary.allocPerFrame}`)
    console.log(`strobe:metric shaped_total=${summary.shapedTotal}`)
    console.log(`strobe:metric over_budget_8_3ms=${summary.overBudget83Ms}`)
    // Only emit when actually present in `RUNE_FRAME_LOG` so missing telemetry never looks like 1/0.
    if (summary.paintPassesMax !== null) {
      console.log(`strobe:metric paint_passes_max=${summary.paintPassesMax}`)
    }
    if (summary.retainedRetryFrames !== null) {
      console.log(`strobe:metric retained_retry_frames=${summary.retainedRetryFrames}`)
    }
  } finally {
    if (child) {
      killPidTree(child.pid)
      await child.exited.catch(() => {})
    }
    rmWithRetry(work, 15, 100)
  }
}

await main()
