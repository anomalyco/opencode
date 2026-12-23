import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import { ShellParse } from "@opencode/core/shell/parse"
import { Wildcard } from "@opencode/core/util/wildcard"

describe("Wildcard.match", () => {
  test("matches globs", () => {
    expect(Wildcard.match("git status", "git *", false)).toBe(true)
    expect(Wildcard.match("git", "git *", false)).toBe(true)
    expect(Wildcard.match("gitk", "git *", false)).toBe(false)
    expect(Wildcard.match("a.b", "a?b", false)).toBe(true)
    expect(Wildcard.match("axb", "a.b", false)).toBe(false)
    expect(Wildcard.match("src\\a\nb.ts", "src/*.ts", false)).toBe(true)
    expect(Wildcard.match("(x)+[y]", "(x)+[*]", false)).toBe(true)
    expect(Wildcard.match("", "*", false)).toBe(true)
    expect(Wildcard.match("abc", "a*b*c*d", false)).toBe(false)
    expect(Wildcard.match("GIT x", "git *", true)).toBe(true)
    expect(Wildcard.match("GIT x", "git *", false)).toBe(false)
  })

  // https://github.com/anomalyco/opencode/issues/75507
  test("stays fast when many wildcards cannot match", () => {
    const text = "@'\n" + "const area = width * height * depth\n".repeat(200) + "'@.Replace"
    const start = performance.now()
    expect(Wildcard.match(text + '("a", "b")', text + " *", true)).toBe(false)
    expect(Wildcard.match("a".repeat(5000), "*a".repeat(200) + "b", false)).toBe(false)
    expect(performance.now() - start).toBeLessThan(1000)
  })

  test("scans a PowerShell here-string full of wildcards", () => {
    const command = `@'\n${"const area = width * height * depth\n".repeat(200)}'@.Replace('a','a') | Out-Null`
    const result = Effect.runSync(ShellParse.scan(command, "pwsh", process.cwd()))
    expect(result.commands.every((item) => Wildcard.match(item.resource, item.save))).toBe(true)
  })
})
