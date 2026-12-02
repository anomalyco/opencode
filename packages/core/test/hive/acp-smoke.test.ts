import { describe, expect, test } from "bun:test"
import { HiveHarness } from "../../src/hive/harness"
import { tmpdir } from "../fixture/tmpdir"

// Talks to the real ACP harnesses installed on this machine (Claude Code via claude-agent-acp, Antigravity via
// `agy acp`, ...). It spawns them and opens a session, so it only runs when asked: OPENCODE_ACP_SMOKE=1.
const enabled = process.env.OPENCODE_ACP_SMOKE === "1"

describe.skipIf(!enabled)("ACP harness smoke", () => {
  for (const entry of HiveHarness.builtins) {
    test(
      `${entry.id}: initializes and lists models when installed`,
      async () => {
        if ((await HiveHarness.locate(entry.command)) === undefined) {
          console.log(`${entry.id}: ${entry.command} not found on PATH, skipped`)
          return
        }
        await using dir = await tmpdir("opencode-acp-smoke-")
        const harness = await HiveHarness.inspect(entry, dir.path)
        console.log(
          `${entry.id}: found=${harness.found} signedIn=${harness.signedIn} models=${harness.models.map((model) => model.id).join(", ")}${harness.problem ? ` problem=${harness.problem}` : ""}`,
        )
        expect(harness.found).toBe(true)
        // A signed-out harness must say how to sign in instead of listing models.
        if (harness.signedIn === false) return expect(harness.problem).toMatch(/login/i)
        expect(harness.models.length).toBeGreaterThan(0)
      },
      // Each harness starts a process and its agent runtime once.
      60_000,
    )
  }
})
