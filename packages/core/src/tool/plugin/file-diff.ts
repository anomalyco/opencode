import { FileDiff } from "@opencode/schema/file-diff"
import { formatPatch, structuredPatch } from "diff"

export function fileDiff(
  file: string,
  before: string,
  after: string,
  status: typeof FileDiff.Info.Type.status = "modified",
): typeof FileDiff.Info.Type {
  if (before === "" || after === "") return whole(file, before, after, status)
  const patch = structuredPatch(file, file, before, after)
  let additions = 0
  let deletions = 0
  for (const hunk of patch.hunks)
    for (const line of hunk.lines) {
      if (line[0] === "+") additions++
      else if (line[0] === "-") deletions++
    }
  return { file, patch: formatPatch(patch), status, additions, deletions }
}

// A change from or to an empty file is every line added or removed: the patch `structuredPatch` would build, without
// diffing.
function whole(file: string, before: string, after: string, status: typeof FileDiff.Info.Type.status) {
  const header = `Index: ${file}\n${"=".repeat(67)}\n--- ${file}\n+++ ${file}\n`
  const added = before === ""
  const text = added ? after : before
  if (text === "") return { file, patch: header, status, additions: 0, deletions: 0 }
  const sign = added ? "+" : "-"
  const ended = text.endsWith("\n")
  const body = ended ? text.slice(0, -1) : text
  let count = 1
  for (let index = body.indexOf("\n"); index !== -1; index = body.indexOf("\n", index + 1)) count++
  const range = added ? `@@ -0,0 +1,${count} @@` : `@@ -1,${count} +0,0 @@`
  return {
    file,
    patch: `${header}${range}\n${sign}${body.replaceAll("\n", "\n" + sign)}\n${ended ? "" : "\\ No newline at end of file\n"}`,
    status,
    additions: added ? count : 0,
    deletions: added ? 0 : count,
  }
}

const HUNK_HEADER = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@(.*)$/

const rangeStart = (start: number, count: number) => (count === 0 ? Math.max(0, start - 1) : start)

const hunkHeader = (oldStart: number, oldLines: number, newStart: number, newLines: number, tail: string) =>
  `@@ -${rangeStart(oldStart, oldLines)},${oldLines} +${rangeStart(newStart, newLines)},${newLines} @@${tail}`

const hasMoreAdditions = (lines: ReadonlyArray<string>, from: number) => {
  for (let i = from; i < lines.length && !lines[i]!.startsWith("@@ "); i++) {
    if (lines[i]!.startsWith("+")) return true
  }
  return false
}

/**
 * Bounds a unified diff's `patch` to at most `maxBytes` UTF-8 bytes while preserving `file`, `status`, `additions`,
 * and `deletions`. Kept hunks retain valid headers so diff parsers render the leading preview cleanly; a replacement
 * hunk cut before any `+` line fits is dropped so it never renders as a pure deletion.
 */
export function boundFileDiff(diff: typeof FileDiff.Info.Type, maxBytes: number): typeof FileDiff.Info.Type {
  if (Buffer.byteLength(diff.patch, "utf-8") <= maxBytes) return diff
  const firstHunk = diff.patch.search(/^@@ /m)
  if (firstHunk === -1) return { ...diff, patch: "" }
  const header = diff.patch.slice(0, firstHunk)
  let usedBytes = Buffer.byteLength(header, "utf-8")
  if (usedBytes >= maxBytes) return { ...diff, patch: "" }

  const rawLines = diff.patch.slice(firstHunk).split("\n")
  if (rawLines.at(-1) === "") rawLines.pop()

  const keptHunks: string[] = []
  let index = 0
  while (index < rawLines.length) {
    const match = HUNK_HEADER.exec(rawLines[index]!)
    if (!match) break
    const oldStart = Number(match[1])
    const newStart = Number(match[2])
    const tail = match[3] ?? ""
    index++

    const keptLines: string[] = []
    let keptLinesBytes = 0
    let keptOld = 0
    let keptNew = 0
    let keptAdditions = 0
    let keptDeletions = 0
    let truncated = false

    while (index < rawLines.length && !rawLines[index]!.startsWith("@@ ")) {
      const line = rawLines[index]!
      const marker = rawLines[index + 1]?.startsWith("\\") ? rawLines[index + 1] : undefined
      const nextOld = keptOld + (line.startsWith(" ") || line.startsWith("-") ? 1 : 0)
      const nextNew = keptNew + (line.startsWith(" ") || line.startsWith("+") ? 1 : 0)
      const unitBytes =
        Buffer.byteLength(line, "utf-8") + 1 + (marker === undefined ? 0 : Buffer.byteLength(marker, "utf-8") + 1)
      const headerBytes = Buffer.byteLength(hunkHeader(oldStart, nextOld, newStart, nextNew, tail), "utf-8") + 1
      if (usedBytes + headerBytes + keptLinesBytes + unitBytes > maxBytes) {
        truncated = true
        break
      }
      keptLines.push(line)
      if (marker !== undefined) keptLines.push(marker)
      keptLinesBytes += unitBytes
      keptOld = nextOld
      keptNew = nextNew
      if (line.startsWith("+")) keptAdditions++
      else if (line.startsWith("-")) keptDeletions++
      index += marker === undefined ? 1 : 2
    }

    // Drop a truncated replacement hunk whose `+` lines were all cut off so it never renders as a pure deletion.
    const dropCutReplacement = truncated && keptAdditions === 0 && hasMoreAdditions(rawLines, index)
    if (keptLines.length > 0 && (keptAdditions > 0 || keptDeletions > 0) && !dropCutReplacement) {
      const hunk = `${hunkHeader(oldStart, keptOld, newStart, keptNew, tail)}\n${keptLines.join("\n")}\n`
      usedBytes += Buffer.byteLength(hunk, "utf-8")
      keptHunks.push(hunk)
    }
    if (truncated) break
  }

  return { ...diff, patch: keptHunks.length > 0 ? header + keptHunks.join("") : "" }
}
