// Headless deterministic `--script` benchmark suite running `apps/desktop/scripts/perf-*.json`
// through `perf/helpers/run-script-bench.ts` with `RUNE_FRAME_LOG` enabled.
//
// Works on both:
// - `--profile perf --features frame-profile` builds: reports `cpu.work`, `run.duration`,
//   `memory.peak`, plus all 14 `metric.*` frame-stage metrics parsed from `RUNE_FRAME_LOG`.
// - Plain release builds (without `frame-profile`): reports `cpu.work`, `run.duration`, and
//   `memory.peak` (the optional `metric.*` secondaries are omitted/refused cleanly).
//
// Strobe `cli()` targets require folder variants rather than `exe:<path>`:
//   strobe bench perf/interactions-headless.bench.ts --base <old-dir> --head <new-dir>
//   strobe bench perf/interactions-headless.bench.ts --head <dir> --check
import { join, resolve } from "node:path"
import { bench, cli } from "@hona/strobe"

import { defaultBusyFixturePath, ensureBusyFixture } from "./busy-fixture"
import { quoteArg, resolveVariantExe } from "./helpers/variant"

const helper = join(import.meta.dir, "helpers", "run-script-bench.ts")
const scriptsDir = resolve(import.meta.dir, "../apps/desktop/scripts")

const FRAME_METRICS = [
  "run.duration",
  "memory.peak",
  "metric.frame_p50_ms",
  "metric.frame_p95_ms",
  "metric.frame_p99_ms",
  "metric.paint_cpu_ms",
  "metric.encode_ms",
  "metric.commit_cpu_ms",
  "metric.text_cpu_ms",
  "metric.view_cpu_ms",
  "metric.alloc_per_frame",
  "metric.shaped_total",
  "metric.over_budget_8_3ms",
  "metric.paint_passes_max",
  "metric.retained_retry_frames",
  "metric.first_input_frame_ms",
]

function scriptCase(scriptFile: string, frames: number, hero = false) {
  return {
    primary: "cpu.work",
    ...(hero ? { hero: true } : {}),
    timeout: 180_000,
    metrics: FRAME_METRICS,
    run: async (ctx: { exe: string | null; root: string; variant: "base" | "head"; exec(line?: string): Promise<unknown> }) => {
      const exe = resolveVariantExe({ exe: ctx.exe, root: ctx.root, variant: ctx.variant })
      const fixturePath = ensureBusyFixture(defaultBusyFixturePath())
      const scriptPath = join(scriptsDir, scriptFile)
      await ctx.exec(
        `bun ${quoteArg(helper)} --exe ${quoteArg(exe)} --fixture ${quoteArg(fixturePath)} --script ${quoteArg(scriptPath)} --frames ${frames} --fps 120 --size 1280x820 --scale 1.25 --theme dark --scene session`,
      )
    },
  }
}

export default bench({
  targets: {
    headless: cli(),
  },
  setup() {
    ensureBusyFixture(defaultBusyFixturePath())
  },
  cases: {
    "scroll-busy": scriptCase("perf-scroll-busy.json", 1080, true),
    "type-composer": scriptCase("perf-type-composer.json", 720),
    "toggle-right-pane-empty": scriptCase("perf-toggle-right-pane-empty.json", 480),
    "resize-pane": scriptCase("perf-resize-pane.json", 660),
    "open-modals": scriptCase("perf-open-modals.json", 780),
    "change-model": scriptCase("perf-change-model.json", 720),
    "tab-switch": scriptCase("perf-tab-switch.json", 660),
    "idle-active": scriptCase("perf-idle-active.json", 360),
  },
})
