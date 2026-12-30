import { bench, script } from "@hona/strobe"

export default bench({
  targets: { core: script("./permission.ts") },
  cases: {
    "snapshot tool policy - exact-heavy (3,000 tools, 1,000 rules, 5% wildcard)": {
      primary: "cpu.work",
      async run(ctx) {
        await ctx.call("snapshotPolicyExact")
      },
    },
    "snapshot tool policy - mixed (3,000 tools, 1,000 rules, 16% wildcard)": {
      primary: "cpu.work",
      async run(ctx) {
        await ctx.call("snapshotPolicy")
      },
    },
    "snapshot tool policy - wildcard-heavy (3,000 tools, 1,000 rules, 85% wildcard)": {
      primary: "cpu.work",
      async run(ctx) {
        await ctx.call("snapshotPolicyWildcard")
      },
    },
    "evaluate permission - mixed (100 paths, 1,000 rules)": {
      primary: "cpu.work",
      async run(ctx) {
        await ctx.call("evaluatePolicy")
      },
    },
  },
})
