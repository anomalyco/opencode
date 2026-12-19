import { expect, test } from "bun:test"
import { intraLineRanges } from "../../src/util/intra-line"

const patch = (body: string) => `--- a/example.ts\n+++ b/example.ts\n${body}`

const slice = (line: string, range: { start: number; end: number }) => line.slice(range.start, range.end)

test("highlights only the changed word on both sides of a line pair", () => {
  const removedLine = "const value = foo(alpha)"
  const addedLine = "const value = foo(beta)"
  const result = intraLineRanges(patch(`@@ -1,1 +1,1 @@\n-${removedLine}\n+${addedLine}`), "word")

  expect(result.unified.lines).toEqual([removedLine, addedLine])
  expect(result.unified.ranges.map((range) => range.side)).toEqual(["removed", "added"])
  expect(slice(removedLine, result.unified.ranges[0])).toBe("alpha")
  expect(slice(addedLine, result.unified.ranges[1])).toBe("beta")

  expect(result.left.lines).toEqual([removedLine])
  expect(result.right.lines).toEqual([addedLine])
  expect(slice(result.left.lines[0], result.left.ranges[0])).toBe("alpha")
  expect(slice(result.right.lines[0], result.right.ranges[0])).toBe("beta")
})

test("character mode refines inside a word", () => {
  const result = intraLineRanges(patch(`@@ -1,1 +1,1 @@\n-let name = "release"\n+let name = "released"`), "char")

  expect(result.left.ranges).toEqual([])
  expect(result.right.ranges).toHaveLength(1)
  expect(slice(result.right.lines[0], result.right.ranges[0])).toBe("d")
})

test("keeps context lines in the pane without ranges", () => {
  const result = intraLineRanges(
    patch(`@@ -1,3 +1,3 @@\n const first = 1\n-const second = 2\n+const second = 3\n const third = 3`),
    "word",
  )

  expect(result.unified.lines).toEqual(["const first = 1", "const second = 2", "const second = 3", "const third = 3"])
  expect(result.unified.ranges.map((range) => range.line)).toEqual([1, 2])
  expect(result.left.lines).toEqual(["const first = 1", "const second = 2", "const third = 3"])
  expect(result.left.ranges.map((range) => range.line)).toEqual([1])
  expect(result.right.lines).toEqual(["const first = 1", "const second = 3", "const third = 3"])
  expect(result.right.ranges.map((range) => range.line)).toEqual([1])
})

test("pairs lines by index and leaves extra removals whole-line", () => {
  const result = intraLineRanges(
    patch(`@@ -1,3 +1,2 @@\n-alpha one\n-alpha two\n-alpha three\n+beta one\n+beta two`),
    "word",
  )

  expect(result.left.lines).toEqual(["alpha one", "alpha two", "alpha three"])
  expect(result.right.lines).toEqual(["beta one", "beta two", ""])
  expect(result.left.ranges.every((range) => range.line < 2)).toBe(true)
  expect(new Set(result.right.ranges.map((range) => range.line))).toEqual(new Set([0, 1]))
})

test("pads the shorter split side with empty lines", () => {
  const result = intraLineRanges(patch(`@@ -1,1 +1,2 @@\n-one\n+one\n+two`), "word")

  expect(result.left.lines).toEqual(["one", ""])
  expect(result.right.lines).toEqual(["one", "two"])
  expect(result.left.ranges).toEqual([])
  expect(result.right.ranges).toEqual([])
})

test("leaves unchanged pairs alone", () => {
  const result = intraLineRanges(patch(`@@ -1,1 +1,1 @@\n-same\n+same`), "word")
  expect(result.left.ranges).toEqual([])
  expect(result.right.ranges).toEqual([])
})

test("word mode ignores whitespace-only edits while character mode keeps them", () => {
  const body = `@@ -1,1 +1,1 @@\n-const a = 1;\n+const  a = 1;`
  expect(intraLineRanges(patch(body), "word").right.ranges).toEqual([])
  expect(intraLineRanges(patch(body), "char").right.ranges.length).toBeGreaterThan(0)
})

test("skips the no-newline marker", () => {
  const result = intraLineRanges(
    patch(`@@ -1,1 +1,1 @@\n-before\n+after\n\\ No newline at end of file`),
    "word",
  )
  expect(result.unified.lines).toEqual(["before", "after"])
  expect(result.unified.ranges.length).toBe(2)
})

test("leaves very long lines unrefined", () => {
  const long = "x".repeat(2500)
  const result = intraLineRanges(patch(`@@ -1,1 +1,1 @@\n-${long}\n+${long}y`), "word")
  expect(result.left.ranges).toEqual([])
  expect(result.right.ranges).toEqual([])
})

test("never splits a surrogate pair", () => {
  const result = intraLineRanges(patch(`@@ -1,1 +1,1 @@\n-a😀b\n+a😃b`), "char")
  const line = result.left.lines[0]

  expect(result.left.ranges.length).toBeGreaterThan(0)
  for (const range of result.left.ranges) {
    expect(isLowSurrogate(line.charCodeAt(range.start))).toBe(false)
    expect(isHighSurrogate(line.charCodeAt(range.end - 1))).toBe(false)
  }
})

function isHighSurrogate(code: number) {
  return code >= 0xd800 && code <= 0xdbff
}

function isLowSurrogate(code: number) {
  return code >= 0xdc00 && code <= 0xdfff
}
