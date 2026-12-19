// Runs one deterministic `--script` JSON file against the desktop binary in an isolated temp home
// with `RUNE_FRAME_LOG` enabled, then emits `strobe:metric` lines when `frame-profile` populated it.
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"

import { summarizeFrameLog } from "./frame-log"
import { buildIsolatedEnv, resolveAppExecutable } from "./variant"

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
    ]

    const spawned = Bun.spawn([exe, ...args], {
      cwd: dirname(exe),
      env,
      stdin: "ignore",
      stdout: "ignore",
      stderr: "pipe",
      windowsHide: true,
    })
    child = spawned

    const timer = setTimeout(() => {
      spawned.kill()
    }, timeoutMs)
    const [exitCode, stderrText] = await Promise.all([
      spawned.exited,
      new Response(spawned.stderr).text().catch(() => ""),
    ])
    clearTimeout(timer)
    child = null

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
    console.log(`strobe:metric paint_cpu_ms=${summary.paintCpuMs}`)
    console.log(`strobe:metric encode_ms=${summary.encodeMs}`)
    console.log(`strobe:metric commit_cpu_ms=${summary.commitCpuMs}`)
    console.log(`strobe:metric text_cpu_ms=${summary.textCpuMs}`)
    console.log(`strobe:metric view_cpu_ms=${summary.viewCpuMs}`)
    console.log(`strobe:metric alloc_per_frame=${summary.allocPerFrame}`)
    console.log(`strobe:metric shaped_total=${summary.shapedTotal}`)
    console.log(`strobe:metric over_budget_8_3ms=${summary.overBudget83Ms}`)
    console.log(`strobe:metric paint_passes_max=${summary.paintPassesMax}`)
    console.log(`strobe:metric retained_retry_frames=${summary.retainedRetryFrames}`)
    console.log(`strobe:metric first_input_frame_ms=${summary.firstInputFrameMs}`)
  } finally {
    if (child) {
      child.kill()
      await child.exited.catch(() => {})
    }
    rmWithRetry(work)
  }
}

function rmWithRetry(dir: string): void {
  for (let i = 0; i < 15; i++) {
    try {
      rmSync(dir, { recursive: true, force: true })
      return
    } catch {
      Bun.sleepSync(100)
    }
  }
}

await main()
