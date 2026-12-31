import { expect, test } from "bun:test"
import { splitAddedPatch, splitPatchHunks } from "../../src/util/diff"

test("splits a complete new-file patch into independently numbered chunks", () => {
  const patch = `diff --git a/new.txt b/new.txt
new file mode 100644
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,5 @@
+one
+++value beginning with plus signs
+three
+four
+five`
  const chunks = splitAddedPatch(patch, 2)!
  expect(chunks.map((chunk) => chunk.rows)).toEqual([2, 2, 1])
  expect(chunks.map((chunk) => chunk.patch.match(/@@ -0,0 \+(\d+),(\d+) @@/)?.slice(1))).toEqual([
    ["1", "2"],
    ["3", "2"],
    ["5", "1"],
  ])
  expect(chunks.flatMap((chunk) => chunk.lines)).toEqual([
    "+one",
    "+++value beginning with plus signs",
    "+three",
    "+four",
    "+five",
  ])
  expect(chunks.every((chunk) => chunk.patch.startsWith("diff --git a/new.txt b/new.txt"))).toBe(true)
})

test("retains a missing-final-newline marker only on the last chunk", () => {
  const patch = `--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1,3 @@\n+one\n+two\n+three\n\\ No newline at end of file\n`
  const chunks = splitAddedPatch(patch, 2)!
  expect(chunks).toHaveLength(2)
  expect(chunks[0].patch).not.toContain("No newline")
  expect(chunks[1].patch).toContain("+three\n\\ No newline at end of file")
})

test("does not split partial or mixed patches", () => {
  expect(splitAddedPatch("@@ -1 +1 @@\n-before\n+after", 2)).toBeUndefined()
  expect(splitAddedPatch("@@ -0,0 +1,3 @@\n+one\n+two", 2)).toBeUndefined()
  expect(splitAddedPatch("@@ -0,0 +1,2 @@\n+one\n two", 2)).toBeUndefined()
})

test("counts changed rows from hunk markers without splitting every line", () => {
  const patch = `diff --git a/file.txt b/file.txt
--- a/file.txt
+++ b/file.txt
@@ -1,4 +1,3 @@
 context
-old one
-old two
+new one
 context two
\\ No newline at end of file
@@ -10,0 +10,2 @@
+added one
+added two
`
  const hunks = splitPatchHunks(patch)
  expect(hunks.map((hunk) => hunk.rows)).toEqual([4, 2])
  expect(hunks[0].header).toBe("@@ -1,4 +1,3 @@")
  expect(hunks[1].header).toBe("@@ -10,0 +10,2 @@")
  expect(hunks[1].patch.endsWith("+added one\n+added two\n")).toBe(true)
})

test("treats a single hunk and empty lines as unchanged", () => {
  const single = "@@ -1 +1 @@\n-old\n+new\n"
  expect(splitPatchHunks(single)).toEqual([{ patch: single }])
  const withBlank = "@@ -1,2 +1,2 @@\n a\n\n@@ -5,1 +5,1 @@\n-b\n+c\n"
  expect(splitPatchHunks(withBlank).map((hunk) => hunk.rows)).toEqual([2, 1])
})
