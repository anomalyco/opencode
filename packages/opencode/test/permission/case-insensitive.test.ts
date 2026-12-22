import { expect, test } from "bun:test"
import { Permission } from "../../src/permission"

const darwin = process.platform === "darwin" ? test : test.skip

// macOS volumes ignore case, so `.ENV` opens `.env`: the `*.env: ask` rule must still apply.
darwin("file permission rules match without case on macOS", () => {
  const rules = [
    { permission: "read", pattern: "*", action: "allow" as const },
    { permission: "read", pattern: "*.env", action: "ask" as const },
  ]
  expect(Permission.evaluate("read", "/repo/.ENV", rules).action).toBe("ask")
  expect(Permission.evaluate("read", "/repo/.env", rules).action).toBe("ask")
  expect(Permission.evaluate("read", "/repo/README.md", rules).action).toBe("allow")
})

test("non-path permissions keep case-sensitive matching", () => {
  const rules = [{ permission: "bash", pattern: "rm *", action: "deny" as const }]
  expect(Permission.evaluate("bash", "RM -rf x", rules).action).toBe("ask")
})
