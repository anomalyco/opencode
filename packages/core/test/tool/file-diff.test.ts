import { describe, expect, test } from "bun:test"
import { createTwoFilesPatch, diffLines, parsePatch } from "diff"
import { boundFileDiff, fileDiff } from "../../src/tool/plugin/file-diff"

// The two-pass diff fileDiff replaced: its patch and counts are what fileDiff must still give.
const reference = (file: string, before: string, after: string) => ({
  file,
  patch: createTwoFilesPatch(file, file, before, after),
  status: "modified" as const,
  additions: diffLines(before, after).reduce((sum, item) => sum + (item.added ? (item.count ?? 0) : 0), 0),
  deletions: diffLines(before, after).reduce((sum, item) => sum + (item.removed ? (item.count ?? 0) : 0), 0),
})

const texts = [
  "",
  "\n",
  "\n\n",
  "a",
  "a\n",
  "a\nb",
  "a\nb\n",
  "a\r\nb\r\n",
  "a\r\nb",
  "\r",
  "a\r",
  " \n+\n-x\n\\ No newline at end of file\n",
  "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n",
  "one\nTWO\nthree\nfour\nfive\nsix\nseven\neight\nNINE\nten",
]

// Deterministic texts with shared and changed lines, so hunks split, merge and carry context.
const generated = Array.from({ length: 40 }, (_, seed) => {
  let state = seed + 1
  const next = () => (state = (state * 1103515245 + 12345) % 2147483648)
  const lines = Array.from({ length: next() % 30 }, (_, index) => (next() % 4 === 0 ? `changed ${next() % 5}` : `line ${index}`))
  return lines.join("\n") + (next() % 2 === 0 ? "\n" : "")
})

describe("fileDiff", () => {
  test("gives the same patch and counts as diffing twice", () => {
    const all = [...texts, ...generated]
    for (const before of all)
      for (const after of all) expect(fileDiff("src/a.ts", before, after)).toEqual(reference("src/a.ts", before, after))
  })
})

describe("boundFileDiff", () => {
  test("returns small diffs unchanged", () => {
    const diff = fileDiff("src/a.ts", "one\ntwo\n", "one\nTWO\n")
    expect(boundFileDiff(diff, 4_096)).toBe(diff)
  })

  test("caps oversized diffs to a valid unified diff while keeping exact counts", () => {
    const before = Array.from({ length: 400 }, (_, i) => `line ${i}: before value`).join("\n") + "\n"
    const after = Array.from({ length: 400 }, (_, i) => `line ${i}: after value`).join("\n") + "\n"
    const full = fileDiff("src/large.ts", before, after)
    expect(Buffer.byteLength(full.patch, "utf-8")).toBeGreaterThan(2_048)

    const bounded = boundFileDiff(full, 2_048)
    expect(bounded.file).toBe("src/large.ts")
    expect(bounded.status).toBe("modified")
    expect(bounded.additions).toBe(full.additions)
    expect(bounded.deletions).toBe(full.deletions)
    expect(Buffer.byteLength(bounded.patch, "utf-8")).toBeLessThanOrEqual(2_048)
    expect(bounded.patch.length).toBeGreaterThan(0)

    const parsed = parsePatch(bounded.patch)
    expect(parsed).toHaveLength(1)
    expect(parsed[0]!.hunks.length).toBeGreaterThan(0)
    for (const hunk of parsed[0]!.hunks) {
      const oldCount = hunk.lines.filter((line) => line.startsWith(" ") || line.startsWith("-")).length
      const newCount = hunk.lines.filter((line) => line.startsWith(" ") || line.startsWith("+")).length
      expect(hunk.oldLines).toBe(oldCount)
      expect(hunk.newLines).toBe(newCount)
    }
  })

  test("keeps multi-hunk patches valid when truncated inside a later hunk", () => {
    const beforeLines = Array.from({ length: 80 }, (_, i) => `row-${i}-before`)
    const afterLines = beforeLines.map((line, i) =>
      i === 2 || i === 40 || i === 75 ? line.replace("before", "after") : line,
    )
    const full = fileDiff("src/multi.ts", beforeLines.join("\n") + "\n", afterLines.join("\n") + "\n")
    const budget = Math.floor(Buffer.byteLength(full.patch, "utf-8") * 0.6)
    const bounded = boundFileDiff(full, budget)

    expect(Buffer.byteLength(bounded.patch, "utf-8")).toBeLessThanOrEqual(budget)
    expect(bounded.additions).toBe(3)
    expect(bounded.deletions).toBe(3)
    const parsed = parsePatch(bounded.patch)
    expect(parsed).toHaveLength(1)
    expect(parsed[0]!.hunks.length).toBeGreaterThanOrEqual(1)
  })

  test("uses standard empty-range start when truncation keeps only deletions from a hunk", () => {
    const before = Array.from({ length: 40 }, (_, i) => `old-${i}-${"a".repeat(20)}`).join("\n") + "\n"
    const after = Array.from({ length: 40 }, (_, i) => `new-${i}-${"b".repeat(20)}`).join("\n") + "\n"
    const full = fileDiff("src/del.ts", before, after)
    const bounded = boundFileDiff(full, 300)
    expect(bounded.patch).toContain("+0,0 @@")
    const parsed = parsePatch(bounded.patch)
    expect(parsed).toHaveLength(1)
    expect(parsed[0]!.hunks[0]?.newLines).toBe(0)
  })

  test("clears patch while preserving counts when a single changed line exceeds the budget", () => {
    const full = fileDiff("src/min.json", `{"a":"${"x".repeat(4_000)}"}`, `{"a":"${"y".repeat(4_000)}"}`)
    const bounded = boundFileDiff(full, 1_024)
    expect(bounded).toEqual({
      file: "src/min.json",
      patch: "",
      status: "modified",
      additions: 1,
      deletions: 1,
    })
  })
})
