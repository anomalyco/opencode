import type { FileDiffMetadata } from "@pierre/diffs"
import { expect, test } from "bun:test"
import { diffPatchText } from "./diff-patch-text"

test("rebuilds a unified patch from parsed hunk content", () => {
  const diff = {
    name: "src/app.ts",
    prevName: "src/app.ts",
    hunks: [
      {
        hunkSpecs: "@@ -1,3 +1,3 @@",
        hunkContent: [
          { type: "context", lines: 1, additionLineIndex: 0, deletionLineIndex: 0 },
          { type: "change", deletions: 1, additions: 1, deletionLineIndex: 1, additionLineIndex: 1 },
          { type: "context", lines: 1, additionLineIndex: 2, deletionLineIndex: 2 },
        ],
      },
    ],
    deletionLines: ["const a = 1", "const b = 2", "const c = 3"],
    additionLines: ["const a = 1", "const b = 4", "const c = 3"],
  } as FileDiffMetadata

  expect(diffPatchText(diff)).toBe(
    [
      "diff --git a/src/app.ts b/src/app.ts",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -1,3 +1,3 @@",
      " const a = 1",
      "-const b = 2",
      "+const b = 4",
      " const c = 3",
    ].join("\n"),
  )
})
