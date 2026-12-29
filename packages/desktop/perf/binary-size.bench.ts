// Measures desktop binary sizes (`opencode-desktop.exe` + companion `opencode-desktop.dll` on
// Windows, `.app` Mach-O binary on macOS, ELF binary on Linux), `.text` section size, and
// optional WebAssembly bundle sizes (`app_bg.wasm` / `app_bg.wasm.br`).
//
// Strobe `cli()` targets require folder variants rather than `exe:<path>`:
//   strobe bench perf/binary-size.bench.ts --base <old-dir> --head <new-dir>
//   OPENCODE_PERF_BASE_EXE=<old> OPENCODE_PERF_HEAD_EXE=<new> strobe bench perf/binary-size.bench.ts --base <dir-a> --head <dir-b>
import { join } from "node:path"
import { bench, cli } from "@hona/strobe"

import { quoteArg, resolveVariantExe } from "./helpers/variant"

const helper = join(import.meta.dir, "helpers", "binary-size.ts")

export default bench({
  targets: {
    binary: cli(),
  },
  cases: {
    "binary-size": {
      primary: "metric.size.total_bytes",
      hero: true,
      metrics: [
        "metric.size.dll_bytes",
        "metric.size.exe_bytes",
        "metric.size.text_bytes",
        "metric.size.wasm_bytes",
        "metric.size.wasm_br_bytes",
      ],
      run: async (ctx) => {
        const exe = resolveVariantExe({ exe: ctx.exe, root: ctx.root, variant: ctx.variant })
        await ctx.exec(`bun ${quoteArg(helper)} --target ${quoteArg(exe)}`)
      },
    },
  },
})
