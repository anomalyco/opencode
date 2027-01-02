import { expect, test } from "bun:test"
import { applyPatch, formatPatch, parsePatch, reversePatch, structuredPatch } from "diff"
import { LineDiff } from "./line-diff.js"

const lines = (count: number, line: (index: number) => string) =>
  Array.from({ length: count }, (_, index) => line(index))
const text = (rows: string[], eol = "\n") => rows.map((row) => row + eol).join("")
const base = lines(60, (index) => `line ${index}`)
// Swapped pairs cost edits even though every line is shared.
const edited = base.flatMap((row, index) =>
  index % 6 === 0 ? [base[index + 1], row, `edited ${index}`, "}"] : index % 6 === 1 || index % 13 === 0 ? [] : [row],
)

const cases: [string, string, string][] = [
  ["scattered edits", text(base), text(edited)],
  ["moved blocks", text(base), text([...base.slice(30), ...base.slice(10, 30), ...base.slice(0, 10)])],
  ["reversed", text(base), text(base.toReversed())],
  [
    "repeated lines only",
    text(lines(80, (index) => `r${index % 3}`)),
    text(lines(70, (index) => `r${((index * 7) % 5) % 3}`)),
  ],
  ["crlf", text(base, "\r\n"), text(edited, "\r\n")],
  ["no final newline", base.join("\n"), edited.join("\n")],
  ["final newline added", base.join("\n"), text(edited)],
  ["final newline removed", text(base), edited.join("\n")],
  ["no final newline in context", base.join("\n"), [...edited.slice(0, 30), ...base.slice(40)].join("\n")],
]

// A budget of 0 replaces every gap between anchors; 4 lets the small gaps be searched.
test.each(cases.flatMap(([name, before, after]) => [0, 4].map((budget) => ({ name, before, after, budget }))))(
  "fallback round-trips: $name (budget $budget)",
  ({ before, after, budget }) => {
    expect(LineDiff.exact("f", before, after, { budget })).toBeUndefined()
    const patch = formatPatch(LineDiff.bounded("f", before, after, budget))
    const options = { autoConvertLineEndings: false }
    expect(applyPatch(before, patch, options)).toBe(after)
    expect(applyPatch(after, reversePatch(parsePatch(patch)[0]), options)).toBe(before)
  },
)

test("fallback keeps the lines between scattered edits", () => {
  const before = text(base)
  const after = text(base.map((row, index) => (index % 20 === 0 ? `edited ${index}` : row)))
  const hunks = LineDiff.bounded("f", before, after, 0).hunks
  expect(hunks).toEqual(structuredPatch("f", "f", before, after).hunks)
})

test("within the budget the diff is jsdiff's", () => {
  for (const [, before, after] of cases)
    expect(LineDiff.bounded("f", before, after)).toEqual(structuredPatch("f", "f", before, after))
})

test("lines found on one side only do not count against the budget", () => {
  const before = text(lines(100, (index) => `old ${index}`))
  const after = text(lines(100, (index) => `new ${index}`))
  expect(LineDiff.exact("f", before, after, { budget: 10 })).toEqual(structuredPatch("f", "f", before, after))
})
