import { describe, expect, test } from "bun:test"
import { native } from "#native"
import { VcsPatch } from "@opencode/core/vcs/patch"

describe("Rust native optimization layer", () => {
  test("native shared library loads and reports ABI version 1", () => {
    expect(native.available()).toBe(true)
    expect(native.abiVersion()).toBe(1)
    const mem = native.processMemoryInfo()
    expect(mem.rss_bytes).toBeGreaterThan(0)
  })

  test("VcsPatch.countPatch matches JS baseline on multi-KB unified diffs", () => {
    const hunk = Array.from({ length: 200 }, (_, i) => `+added line ${i}\n-removed line ${i}\n context ${i}\n`).join("")
    const patch = `--- a/file.ts\n+++ b/file.ts\n@@ -1,200 +1,200 @@\n${hunk}`
    expect(patch.length).toBeGreaterThan(4096)
    expect(VcsPatch.countPatch(patch)).toEqual({ additions: 200, deletions: 200 })
  })
})
