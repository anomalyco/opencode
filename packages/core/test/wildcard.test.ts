import { describe, expect, test } from "bun:test"
import { Wildcard } from "@opencode/core/util/wildcard"

describe("Wildcard.match", () => {
  test("matches literals, glob tokens, and trailing space-star", () => {
    expect(Wildcard.match("bash", "bash")).toBe(true)
    expect(Wildcard.match("bash", "zsh")).toBe(false)
    expect(Wildcard.match("file1.txt", "file?.txt")).toBe(true)
    expect(Wildcard.match("file12.txt", "file?.txt")).toBe(false)
    expect(Wildcard.match("git", "git *")).toBe(true)
    expect(Wildcard.match("git push", "git *")).toBe(true)
    expect(Wildcard.match("gits", "git *")).toBe(false)
    expect(Wildcard.match("first\nsecond", "first*")).toBe(true)
  })

  test("treats regex metacharacters as literals", () => {
    expect(Wildcard.match("file.txt", "file.txt")).toBe(true)
    expect(Wildcard.match("fileTtxt", "file.txt")).toBe(false)
    expect(Wildcard.match("a(b)", "a(b)")).toBe(true)
    expect(Wildcard.match("a+b(c)[d]{e}|f^g$h", "a+b(c)[d]{e}|f^g$h")).toBe(true)
    expect(Wildcard.match("browser", "b.owser")).toBe(false)
    expect(Wildcard.match("b.owser", "b.owser")).toBe(true)
  })

  test("normalizes backslashes on both sides", () => {
    expect(Wildcard.match("C:\\Users\\al\\repo", "C:/Users/al/*")).toBe(true)
    expect(Wildcard.match("C:/Users/al/repo", "C:\\Users\\al\\*")).toBe(true)
    expect(Wildcard.match("C:\\Users\\al\\repo", "C:/Users/al/repo")).toBe(true)
    expect(Wildcard.match("C:/Users/al/repo", "C:\\Users\\al\\repo")).toBe(true)
    expect(Wildcard.match("C:/Users/al/repo", "C:/Users/al/other")).toBe(false)
  })

  test("ignoreCase and platform flags keep case-sensitivity distinct", () => {
    expect(Wildcard.match(".OPENCODE/x", ".opencode/*", true)).toBe(true)
    expect(Wildcard.match("Tabs.List", "tabs.list", true)).toBe(true)
    expect(Wildcard.match(".OPENCODE/x", ".opencode/*")).toBe(process.platform === "win32")
    expect(Wildcard.match("Tabs.List", "tabs.list")).toBe(process.platform === "win32")
  })

  test("does not let a cached case-sensitive miss satisfy ignoreCase", () => {
    expect(Wildcard.match("Tabs.List", "tabs.list")).toBe(process.platform === "win32")
    expect(Wildcard.match("Tabs.List", "tabs.list", true)).toBe(true)
    expect(Wildcard.match("Tabs.List", "tabs.list")).toBe(process.platform === "win32")
  })

  test("matches unicode literals and globs", () => {
    expect(Wildcard.match("café", "café")).toBe(true)
    expect(Wildcard.match("café", "CAFÉ")).toBe(process.platform === "win32")
    expect(Wildcard.match("café-x", "café*")).toBe(true)
    expect(Wildcard.match("cafe", "café*")).toBe(false)
  })

  test("keeps matching after more than 512 distinct patterns", () => {
    const count = 1000
    for (let i = 0; i < count; i++) {
      expect(Wildcard.match(`tool-${i}`, `tool-${i}`)).toBe(true)
      expect(Wildcard.match(`tool-${i}`, `tool-${i}-no`)).toBe(false)
      expect(Wildcard.match(`tool-${i}-extra`, `tool-${i}*`)).toBe(true)
    }
    expect(Wildcard.match("tool-0", "tool-0")).toBe(true)
    expect(Wildcard.match("tool-0", "tool-1")).toBe(false)
    expect(Wildcard.match("tool-999-extra", "tool-999*")).toBe(true)
    expect(Wildcard.match("TOOL-0", "tool-0", true)).toBe(true)
    expect(Wildcard.match("TOOL-0", "tool-0")).toBe(process.platform === "win32")
  })

  test("keeps matching when distinct patterns exceed the cache bound", () => {
    const count = 9000
    for (let i = 0; i < count; i++) {
      expect(Wildcard.match(`evict-${i}`, `evict-${i}`)).toBe(true)
    }
    expect(Wildcard.match("evict-0", "evict-0")).toBe(true)
    expect(Wildcard.match("evict-0", "evict-1")).toBe(false)
    expect(Wildcard.match("evict-8999-z", "evict-8999*")).toBe(true)
    expect(Wildcard.match("file.txt", "file.txt")).toBe(true)
    expect(Wildcard.match("fileTtxt", "file.txt")).toBe(false)
    expect(Wildcard.match("git push", "git *")).toBe(true)
    expect(Wildcard.match("gits", "git *")).toBe(false)
  })
})
