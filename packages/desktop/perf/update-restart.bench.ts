// Click-update / supervisor swap -> replacement window ready and interactive benchmark for
// Windows and macOS. Uses Strobe's `cli()` target driving `perf/helpers/run-update-restart.ts`
// because the old process exits and a replacement process spawns (which triggers `RunIncomplete`
// on `native()`).
//
// Works on both older builds (parsing `<updates>/apply.log` + `--launch-marks`) and newer builds
// (reading `<updates>/apply-timing.json`). Set `OPENCODE_UPDATE_CLICK_MODE=1` (with
// `OPENCODE_UPDATE_CLICK_SCRIPT`) to measure full in-app click-to-restart on signed builds.
//
// Strobe `cli()` targets require folder variants rather than `exe:<path>`:
//   strobe bench perf/update-restart.bench.ts --base <old-dir> --head <new-dir>
//   strobe bench perf/update-restart.bench.ts --head <dir> --check --params scenario=same_vol
import { join } from "node:path"
import { bench, cli } from "@hona/strobe"

import { defaultBusyFixturePath, ensureBusyFixture } from "./busy-fixture"
import { quoteArg, resolveVariantExe } from "./helpers/variant"

const helper = join(import.meta.dir, "helpers", "run-update-restart.ts")

export default bench({
  targets: {
    updater: cli(),
  },
  params: {
    scenario: ["same_vol"] as const,
  },
  setup() {
    ensureBusyFixture(defaultBusyFixturePath())
  },
  cases: {
    "update-restart": {
      primary: "metric.update.total_input_ready_ms",
      hero: true,
      timeout: 120_000,
      metrics: [
        "metric.update.total_first_frame_ms",
        "metric.update.verify_ms",
        "metric.update.helper_age_ms",
        "metric.update.exit_ms",
        "metric.update.ident_ms",
        "metric.update.place_ms",
        "metric.update.spawn_ms",
        "metric.update.ready_ms",
        "metric.update.full_dll_hashes",
        "metric.update.dll_bytes",
      ],
      run: async (ctx) => {
        const exe = resolveVariantExe({ exe: ctx.exe, root: ctx.root, variant: ctx.variant })
        const fixturePath = ensureBusyFixture(defaultBusyFixturePath())
        const mode = process.env.OPENCODE_UPDATE_CLICK_MODE === "1" ? "full-click" : "helper-swap"
        await ctx.exec(
          `bun ${quoteArg(helper)} --exe ${quoteArg(exe)} --fixture ${quoteArg(fixturePath)} --scenario ${quoteArg(ctx.params.scenario)} --mode ${quoteArg(mode)}`,
        )
      },
    },
  },
})
