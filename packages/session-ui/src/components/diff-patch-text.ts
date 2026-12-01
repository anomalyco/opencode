import type { FileDiffMetadata } from "@pierre/diffs"

/** Rebuilds a readable unified patch from Pierre's parsed diff metadata, for the viewer's Copy button. */
export function diffPatchText(diff: FileDiffMetadata) {
  const before = diff.prevName ?? diff.name
  const lines = [`diff --git a/${before} b/${diff.name}`, `--- a/${before}`, `+++ b/${diff.name}`]

  for (const hunk of diff.hunks) {
    lines.push(
      hunk.hunkSpecs ?? `@@ -${hunk.deletionStart},${hunk.deletionCount} +${hunk.additionStart},${hunk.additionCount} @@`,
    )

    for (const part of hunk.hunkContent) {
      if (part.type === "context") {
        const start = part.additionLineIndex

        for (const line of diff.additionLines.slice(start, start + part.lines)) lines.push(` ${line}`)
        continue
      }

      const oldStart = part.deletionLineIndex
      const newStart = part.additionLineIndex

      for (const line of diff.deletionLines.slice(oldStart, oldStart + part.deletions)) lines.push(`-${line}`)
      for (const line of diff.additionLines.slice(newStart, newStart + part.additions)) lines.push(`+${line}`)
    }
  }

  return lines.join("\n")
}
