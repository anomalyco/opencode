import { describe, expect, test } from "bun:test"
import { applyPatch, createTwoFilesPatch, diffLines, parsePatch } from "diff"
import { fileDiff } from "../../src/tool/plugin/file-diff"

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

  test("matches reference on small edits inside large files", () => {
    const lines = Array.from({ length: 400 }, (_, i) => `export const item_${i} = "padding_value_${i}";`)
    const before = lines.join("\n") + "\n"
    const cases: Array<[string, string]> = [
      [before, before],
      [before, ["FIRST_NEW", ...lines.slice(1)].join("\n") + "\n"],
      [before, [...lines.slice(0, 200), "prefix_" + lines[200], ...lines.slice(201)].join("\n") + "\n"],
      [before, [...lines.slice(0, 399), "LAST_NEW"].join("\n")],
      [lines.join("\r\n") + "\r\n", [...lines.slice(0, 150), "CRLF_NEW", ...lines.slice(151)].join("\r\n") + "\r\n"],
    ]
    for (const [oldText, newText] of cases) {
      expect(fileDiff("src/big.ts", oldText, newText)).toEqual(reference("src/big.ts", oldText, newText))
    }
  })

  test("preserves leading empty line in hunk context on large files", () => {
    const lines = ["", ...Array.from({ length: 400 }, (_, i) => `export const item_${i} = "padding_value_${i}";`)]
    const before = lines.join("\n") + "\n"
    for (const target of [1, 3, 4]) {
      const next = lines.slice()
      next[target] = `CHANGED_${target}`
      const after = next.join("\n") + "\n"
      const result = fileDiff("src/leading-blank.ts", before, after)
      expect(result).toEqual(reference("src/leading-blank.ts", before, after))
      expect(applyPatch(before, result.patch)).toBe(after)
    }
  })

  test("produces valid round-tripping patches and exact counts on large diverging and repetitive files", () => {
    const base = Array.from({ length: 1200 }, (_, i) => `export function fn_${i}(x: number) { return x + ${i}; }`)
    const mutated = base.flatMap((line, i) => {
      if (i % 5 === 0) return [`export function fn_${i}(x: number) { return x * ${i + 1}; }`]
      if (i % 11 === 0) return []
      if (i % 13 === 0) return [line, `const trace_${i} = true;`]
      return [line]
    })
    const repeatedBefore = Array.from({ length: 600 }, (_, i) => `dup_${i % 4}`).join("\n") + "\n"
    const repeatedAfter = Array.from({ length: 600 }, (_, i) => `dup_${(i * 3) % 4}`).join("\n") + "\n"
    const gapBefore = [...base.slice(0, 400)]
    gapBefore.splice(150, 0, ...Array.from({ length: 24 }, (_, i) => `brace_${i % 3}`))
    const gapAfter = [...base.slice(0, 400)]
    gapAfter.splice(150, 0, ...Array.from({ length: 24 }, (_, i) => (i === 10 ? "brace_changed" : `brace_${i % 3}`)))
    gapAfter[0] = "start_changed"
    gapAfter[gapAfter.length - 1] = "end_changed"

    const cases: Array<[string, string]> = [
      [base.join("\n") + "\n", mutated.join("\n") + "\n"],
      [base.join("\n"), mutated.join("\n")],
      [base.join("\r\n") + "\r\n", mutated.join("\r\n") + "\r\n"],
      [repeatedBefore, repeatedAfter],
      [gapBefore.join("\n") + "\n", gapAfter.join("\n") + "\n"],
    ]
    for (const [oldText, newText] of cases) {
      const result = fileDiff("src/large.ts", oldText, newText)
      expect(applyPatch(oldText, result.patch)).toBe(newText)
      const hunks = parsePatch(result.patch)[0]?.hunks ?? []
      const additions = hunks.reduce((sum, h) => sum + h.lines.filter((l) => l[0] === "+").length, 0)
      const deletions = hunks.reduce((sum, h) => sum + h.lines.filter((l) => l[0] === "-").length, 0)
      expect(result.additions).toBe(additions)
      expect(result.deletions).toBe(deletions)
    }
  })

  test("preserves exact Myers diff on large repetitive alternating JSON gaps", () => {
    const lines = Array.from({ length: 1000 }, (_, i) => (i % 2 === 0 ? '  { "enabled": true' : "  },"))
    const edited = lines.map((line, i) => (i === 100 || i === 900 ? '  { "enabled": false' : line))
    const before = lines.join("\n") + "\n"
    const after = edited.join("\n") + "\n"

    const result = fileDiff("src/flags.json", before, after)
    expect(result.additions).toBe(2)
    expect(result.deletions).toBe(2)
    expect(result).toEqual(reference("src/flags.json", before, after))
    expect(applyPatch(before, result.patch)).toBe(after)

    // Same repetitive block embedded between unique matching anchors with edits elsewhere in the file.
    const wrappedBefore = ['"header": "v1",', '"items": [', ...lines, "],", '"footer": "v1"'].join("\n") + "\n"
    const wrappedAfter = ['"header": "v2",', '"items": [', ...edited, "],", '"footer": "v2"'].join("\n") + "\n"
    const wrapped = fileDiff("src/wrapped.json", wrappedBefore, wrappedAfter)
    expect(wrapped.additions).toBe(4)
    expect(wrapped.deletions).toBe(4)
    expect(applyPatch(wrappedBefore, wrapped.patch)).toBe(wrappedAfter)
  })
})
