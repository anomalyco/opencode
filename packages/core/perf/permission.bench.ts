import { bench, script } from "@hona/strobe"

export default bench({
  targets: { core: script("./permission.ts") },
  cases: {
    "snapshot tool policy (3,000 tools, 1,000 rules)": {
      primary: "cpu.work",
      async run(ctx) {
        await ctx.call("snapshotPolicy")
      },
    },
    "evaluate permission (100 paths, 1,000 rules)": {
      primary: "cpu.work",
      async run(ctx) {
        await ctx.call("evaluatePolicy")
      },
    },
  },
})
