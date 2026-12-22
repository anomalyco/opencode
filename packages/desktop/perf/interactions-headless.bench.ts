// Headless deterministic `--script` benchmark suite running `apps/desktop/scripts/perf-*.json`
// through `perf/helpers/run-script-bench.ts` with `RUNE_FRAME_LOG` enabled.
//
// Works on both:
// - `--profile perf --features frame-profile` builds: reports `cpu.work`, `run.duration`,
//   `memory.peak`, plus `metric.*` frame-stage metrics parsed from `RUNE_FRAME_LOG`
//   (`paint_passes_max` and `retained_retry_frames` are emitted only when present in the log,
//   never hardcoded to 1/0).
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
  "metric.frame_max_ms",
  "metric.input_frame_max_ms",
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
]

function scriptCase(
  scriptFile: string,
  frames: number,
  opts: { hero?: boolean; scene?: string; tabLayout?: "horizontal" | "vertical" } = {},
) {
  return {
    primary: "cpu.work",
    ...(opts.hero ? { hero: true } : {}),
    timeout: 180_000,
    metrics: FRAME_METRICS,
    run: async (ctx: { exe: string | null; root: string; variant: "base" | "head"; exec(line?: string): Promise<unknown> }) => {
      const exe = resolveVariantExe({ exe: ctx.exe, root: ctx.root, variant: ctx.variant })
      const fixturePath = ensureBusyFixture(defaultBusyFixturePath())
      const scriptPath = join(scriptsDir, scriptFile)
      const scene = opts.scene ?? "session"
      const layoutArg = opts.tabLayout ? ` --tab-layout ${quoteArg(opts.tabLayout)}` : ""
      await ctx.exec(
        `bun ${quoteArg(helper)} --exe ${quoteArg(exe)} --fixture ${quoteArg(fixturePath)} --script ${quoteArg(scriptPath)} --frames ${frames} --fps 120 --size 1280x820 --scale 1.25 --theme dark --scene ${quoteArg(scene)}${layoutArg}`,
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
    "scroll-busy": scriptCase("perf-scroll-busy.json", 1080, { hero: true }),
    "type-composer": scriptCase("perf-type-composer.json", 720),
    "toggle-right-pane-empty": scriptCase("perf-toggle-right-pane-empty.json", 480),
    // Top-tab layout has no sidebar (`TabLayout::has_sidebar`), so launch in vertical/side-tab
    // layout (`sidebar_open` defaults to true) so `sidebar-resize` is mounted.
    "resize-pane": scriptCase("perf-resize-pane.json", 660, { scene: "layout-side-tabs", tabLayout: "vertical" }),
    "open-modals": scriptCase("perf-open-modals.json", 780),
    "change-model": scriptCase("perf-change-model.json", 720),
    "tab-switch": scriptCase("perf-tab-switch.json", 660),
    "idle-active": scriptCase("perf-idle-active.json", 360),
  },
})
