import { FileDiff } from "@opencode/schema/file-diff"
import { diffArrays, formatPatch, structuredPatch } from "diff"

const contextLines = 4
// Small inputs go directly to jsdiff so tie-breaking on repeated lines stays identical to createTwoFilesPatch.
const directMyersBytes = 4096
// Bounded Myers window (in total old+new lines after prefix/suffix trimming) before switching to patience anchoring.
const smallWindowLines = 256
// Max gap side length for exact Uint16Array LCS when a patience gap has no unique anchors.
const maxGapLcsSide = 128
// Edit-distance and wall-clock caps for bounded Myers on large anchor-free patience gaps.
const gapMyersMaxEditLength = 256
const gapMyersTimeoutMs = 100
const maxHeaderRule = "=".repeat(67)

export function fileDiff(
  file: string,
  before: string,
  after: string,
  status: typeof FileDiff.Info.Type.status = "modified",
): typeof FileDiff.Info.Type {
  if (before === after) return { file, patch: patchHeader(file), status, additions: 0, deletions: 0 }
  if (before === "" || after === "") return whole(file, before, after, status)
  if (before.length + after.length <= directMyersBytes) return fromStructuredPatch(file, before, after, 0, status)

  const trimmed = trimSharedBounds(before, after)
  const windowStart = stepBackLines(before, trimmed.prefixEnd, contextLines)
  const skippedLines = countNewlines(before, 0, windowStart)
  const suffixContext = stepForwardLines(before, trimmed.oldEnd, contextLines) - trimmed.oldEnd
  const oldSlice = before.slice(windowStart, trimmed.oldEnd + suffixContext)
  const newSlice = after.slice(windowStart, trimmed.newEnd + suffixContext)

  const midOldLines = countLinesInSlice(before, trimmed.prefixEnd, trimmed.oldEnd)
  const midNewLines = countLinesInSlice(after, trimmed.prefixEnd, trimmed.newEnd)
  if (midOldLines + midNewLines <= smallWindowLines) {
    return fromStructuredPatch(file, oldSlice, newSlice, skippedLines, status)
  }

  const oldLines = splitLines(oldSlice)
  const newLines = splitLines(newSlice)
  const ops = patienceDiff(oldLines, newLines)
  return formatOps(file, oldLines, newLines, ops, skippedLines + 1, status)
}

function patchHeader(file: string) {
  return `Index: ${file}\n${maxHeaderRule}\n--- ${file}\n+++ ${file}\n`
}

function fromStructuredPatch(
  file: string,
  before: string,
  after: string,
  lineOffset: number,
  status: typeof FileDiff.Info.Type.status,
): typeof FileDiff.Info.Type {
  const patch = structuredPatch(file, file, before, after)
  let additions = 0
  let deletions = 0
  for (const hunk of patch.hunks) {
    if (lineOffset > 0) {
      hunk.oldStart += lineOffset
      hunk.newStart += lineOffset
    }
    for (const line of hunk.lines) {
      if (line[0] === "+") {
        additions++
        continue
      }
      if (line[0] === "-") deletions++
    }
  }
  return { file, patch: formatPatch(patch), status, additions, deletions }
}

/**
 * Finds line-aligned byte offsets bounding the differing middle of `before` and `after`.
 * Both suffix offsets are guaranteed to start at index 0 or immediately after `\n`.
 */
function trimSharedBounds(before: string, after: string) {
  const minLen = Math.min(before.length, after.length)
  let prefix = 0
  while (prefix < minLen && before.charCodeAt(prefix) === after.charCodeAt(prefix)) prefix++
  const prefixEnd = prefix === 0 ? 0 : before.lastIndexOf("\n", prefix - 1) + 1

  const maxSuffix = minLen - prefixEnd
  let suffix = 0
  while (
    suffix < maxSuffix &&
    before.charCodeAt(before.length - 1 - suffix) === after.charCodeAt(after.length - 1 - suffix)
  ) {
    suffix++
  }

  const oldSuf = before.length - suffix
  const newSuf = after.length - suffix
  if (suffix === 0) return { prefixEnd, oldEnd: oldSuf, newEnd: newSuf }

  const oldAtBoundary = oldSuf === 0 || before.charCodeAt(oldSuf - 1) === 10
  const newAtBoundary = newSuf === 0 || after.charCodeAt(newSuf - 1) === 10
  if (oldAtBoundary && newAtBoundary) return { prefixEnd, oldEnd: oldSuf, newEnd: newSuf }

  const nextNl = before.indexOf("\n", oldSuf)
  const advance = nextNl === -1 ? before.length - oldSuf : nextNl + 1 - oldSuf
  return { prefixEnd, oldEnd: oldSuf + advance, newEnd: newSuf + advance }
}

function stepBackLines(text: string, offset: number, count: number) {
  let pos = offset
  for (let i = 0; i < count && pos > 0; i++) {
    if (pos <= 1) return 0
    const prevNl = text.lastIndexOf("\n", pos - 2)
    pos = prevNl === -1 ? 0 : prevNl + 1
  }
  return pos
}

function stepForwardLines(text: string, offset: number, count: number) {
  let pos = offset
  for (let i = 0; i < count && pos < text.length; i++) {
    const nextNl = text.indexOf("\n", pos)
    if (nextNl === -1) return text.length
    pos = nextNl + 1
  }
  return pos
}

function countNewlines(text: string, start: number, end: number) {
  let count = 0
  let index = start
  while (index < end) {
    const nextNl = text.indexOf("\n", index)
    if (nextNl === -1 || nextNl >= end) break
    count++
    index = nextNl + 1
  }
  return count
}

function countLinesInSlice(text: string, start: number, end: number) {
  if (start >= end) return 0
  const newlines = countNewlines(text, start, end)
  return text.charCodeAt(end - 1) === 10 ? newlines : newlines + 1
}

function splitLines(text: string) {
  const lines: string[] = []
  let start = 0
  while (start < text.length) {
    const nextNl = text.indexOf("\n", start)
    if (nextNl === -1) {
      lines.push(text.slice(start))
      break
    }
    lines.push(text.slice(start, nextNl + 1))
    start = nextNl + 1
  }
  return lines
}

// Flat triples: [kind, start, end] where kind 0 = equal (old range), 1 = delete (old range), 2 = insert (new range).
function emitOp(ops: number[], kind: number, start: number, end: number) {
  if (start >= end) return
  const len = ops.length
  if (len >= 3 && ops[len - 3] === kind && ops[len - 1] === start) {
    ops[len - 1] = end
    return
  }
  ops.push(kind, start, end)
}

/**
 * Iterative patience diff over line arrays. Anchors on lines that occur exactly once in both subranges via
 * O(U log U) LIS, solves small anchor-free gaps with exact LCS DP, tries bounded Myers on larger anchor-free
 * gaps within a shared quadratic edit budget, and falls back to delete+insert only when that bound is exceeded.
 */
function patienceDiff(oldLines: string[], newLines: string[]) {
  const ops: number[] = []
  // Cap cumulative anchor scans so pathological cascade inputs stay strictly O(N log N).
  let anchorScanBudget = (oldLines.length + newLines.length) * 8
  // Shared O(d^2) edit budget across large anchor-free gaps so many diverging gaps cannot multiply worst-case time.
  let myersWorkBudget = gapMyersMaxEditLength * gapMyersMaxEditLength
  // Stack frame: [task, oStart, oEnd, nStart, nEnd] where task 0 = emit equal, 1 = diff range.
  const stack: number[] = [1, 0, oldLines.length, 0, newLines.length]

  while (stack.length > 0) {
    let nEnd = stack.pop()!
    let nStart = stack.pop()!
    let oEnd = stack.pop()!
    let oStart = stack.pop()!
    const task = stack.pop()!

    if (task === 0) {
      emitOp(ops, 0, oStart, oEnd)
      continue
    }

    const prefixStart = oStart
    while (oStart < oEnd && nStart < nEnd && oldLines[oStart] === newLines[nStart]) {
      oStart++
      nStart++
    }
    if (oStart > prefixStart) emitOp(ops, 0, prefixStart, oStart)

    const suffixEnd = oEnd
    while (oEnd > oStart && nEnd > nStart && oldLines[oEnd - 1] === newLines[nEnd - 1]) {
      oEnd--
      nEnd--
    }
    if (oEnd < suffixEnd) stack.push(0, oEnd, suffixEnd, 0, 0)

    const oLen = oEnd - oStart
    const nLen = nEnd - nStart
    if (oLen === 0) {
      emitOp(ops, 2, nStart, nEnd)
      continue
    }
    if (nLen === 0) {
      emitOp(ops, 1, oStart, oEnd)
      continue
    }
    if (oLen === 1 && nLen === 1) {
      emitOp(ops, 1, oStart, oEnd)
      emitOp(ops, 2, nStart, nEnd)
      continue
    }

    const canAnchor = anchorScanBudget >= oLen + nLen
    if (canAnchor) anchorScanBudget -= oLen + nLen
    const anchors = canAnchor ? findUniqueAnchors(oldLines, newLines, oStart, oEnd, nStart, nEnd) : undefined
    if (anchors !== undefined) {
      const count = anchors.oldIdx.length
      const lastO = anchors.oldIdx[count - 1]! + 1
      const lastN = anchors.newIdx[count - 1]! + 1
      if (lastO < oEnd || lastN < nEnd) stack.push(1, lastO, oEnd, lastN, nEnd)

      for (let k = count - 1; k >= 0; k--) {
        const ao = anchors.oldIdx[k]!
        const an = anchors.newIdx[k]!
        stack.push(0, ao, ao + 1, 0, 0)
        const prevO = k > 0 ? anchors.oldIdx[k - 1]! + 1 : oStart
        const prevN = k > 0 ? anchors.newIdx[k - 1]! + 1 : nStart
        if (prevO < ao || prevN < an) stack.push(1, prevO, ao, prevN, an)
      }
      continue
    }

    if (oLen <= maxGapLcsSide && nLen <= maxGapLcsSide) {
      emitSmallLcs(oldLines, newLines, oStart, oEnd, nStart, nEnd, ops)
      continue
    }

    const gapMaxEdit = Math.floor(Math.sqrt(myersWorkBudget))
    if (gapMaxEdit > 0 && Math.abs(oLen - nLen) <= gapMaxEdit) {
      const edits = emitBoundedMyers(oldLines, newLines, oStart, oEnd, nStart, nEnd, ops, gapMaxEdit)
      if (edits !== undefined) {
        myersWorkBudget -= edits * edits
        continue
      }
      myersWorkBudget = 0
    }

    emitOp(ops, 1, oStart, oEnd)
    emitOp(ops, 2, nStart, nEnd)
  }

  return ops
}

function findUniqueAnchors(
  oldLines: string[],
  newLines: string[],
  oStart: number,
  oEnd: number,
  nStart: number,
  nEnd: number,
) {
  const oLen = oEnd - oStart
  const oldPos = new Map<string, number>()
  for (let i = oStart; i < oEnd; i++) {
    const line = oldLines[i]!
    oldPos.set(line, oldPos.has(line) ? -1 : i)
  }

  const matchNew = new Int32Array(oLen)
  matchNew.fill(-1)
  let uniqueCount = 0
  for (let j = nStart; j < nEnd; j++) {
    const oi = oldPos.get(newLines[j]!)
    if (oi === undefined || oi < 0) continue
    const slot = oi - oStart
    const current = matchNew[slot]!
    if (current === -1) {
      matchNew[slot] = j
      uniqueCount++
      continue
    }
    if (current >= 0) {
      matchNew[slot] = -2
      uniqueCount--
    }
  }
  if (uniqueCount === 0) return undefined

  const pairO = new Int32Array(uniqueCount)
  const pairN = new Int32Array(uniqueCount)
  let pairCount = 0
  for (let k = 0; k < oLen; k++) {
    const nj = matchNew[k]!
    if (nj < 0) continue
    pairO[pairCount] = oStart + k
    pairN[pairCount] = nj
    pairCount++
  }

  const tails = new Int32Array(pairCount)
  const tailIdx = new Int32Array(pairCount)
  const prev = new Int32Array(pairCount)
  let lisLen = 0
  for (let i = 0; i < pairCount; i++) {
    const value = pairN[i]!
    let lo = 0
    let hi = lisLen
    while (lo < hi) {
      const mid = (lo + hi) >>> 1
      if (tails[mid]! < value) {
        lo = mid + 1
        continue
      }
      hi = mid
    }
    tails[lo] = value
    tailIdx[lo] = i
    prev[i] = lo > 0 ? tailIdx[lo - 1]! : -1
    if (lo === lisLen) lisLen++
  }

  const oldIdx = new Int32Array(lisLen)
  const newIdx = new Int32Array(lisLen)
  let cursor = tailIdx[lisLen - 1]!
  for (let k = lisLen - 1; k >= 0; k--) {
    oldIdx[k] = pairO[cursor]!
    newIdx[k] = pairN[cursor]!
    cursor = prev[cursor]!
  }
  return { oldIdx, newIdx }
}

function emitSmallLcs(
  oldLines: string[],
  newLines: string[],
  oStart: number,
  oEnd: number,
  nStart: number,
  nEnd: number,
  ops: number[],
) {
  const oLen = oEnd - oStart
  const nLen = nEnd - nStart
  const width = nLen + 1
  const table = new Uint16Array((oLen + 1) * width)
  for (let i = oLen - 1; i >= 0; i--) {
    const row = i * width
    const nextRow = row + width
    const line = oldLines[oStart + i]!
    for (let j = nLen - 1; j >= 0; j--) {
      table[row + j] =
        line === newLines[nStart + j]!
          ? table[nextRow + j + 1]! + 1
          : Math.max(table[nextRow + j]!, table[row + j + 1]!)
    }
  }

  let i = 0
  let j = 0
  let delStart = oStart
  let addStart = nStart
  while (i < oLen && j < nLen) {
    if (oldLines[oStart + i] === newLines[nStart + j]) {
      emitOp(ops, 1, delStart, oStart + i)
      emitOp(ops, 2, addStart, nStart + j)
      emitOp(ops, 0, oStart + i, oStart + i + 1)
      i++
      j++
      delStart = oStart + i
      addStart = nStart + j
      continue
    }
    if (table[(i + 1) * width + j]! >= table[i * width + j + 1]!) {
      i++
      continue
    }
    j++
  }
  emitOp(ops, 1, delStart, oEnd)
  emitOp(ops, 2, addStart, nEnd)
}

function emitBoundedMyers(
  oldLines: string[],
  newLines: string[],
  oStart: number,
  oEnd: number,
  nStart: number,
  nEnd: number,
  ops: number[],
  maxEditLength: number,
) {
  const changes = diffArrays(oldLines.slice(oStart, oEnd), newLines.slice(nStart, nEnd), {
    maxEditLength,
    timeout: gapMyersTimeoutMs,
  })
  if (changes === undefined) return undefined
  let oi = oStart
  let ni = nStart
  let edits = 0
  for (const change of changes) {
    const count = change.count
    if (change.removed) {
      emitOp(ops, 1, oi, oi + count)
      oi += count
      edits += count
      continue
    }
    if (change.added) {
      emitOp(ops, 2, ni, ni + count)
      ni += count
      edits += count
      continue
    }
    emitOp(ops, 0, oi, oi + count)
    oi += count
    ni += count
  }
  return edits
}

function formatOps(
  file: string,
  oldLines: string[],
  newLines: string[],
  ops: number[],
  baseLine: number,
  status: typeof FileDiff.Info.Type.status,
): typeof FileDiff.Info.Type {
  const out = [`Index: ${file}`, maxHeaderRule, `--- ${file}`, `+++ ${file}`]
  let additions = 0
  let deletions = 0
  let oldLine = baseLine
  let newLine = baseLine
  let hunkOldStart = 0
  let hunkNewStart = 0
  let hunkLines: string[] = []

  const pushLine = (prefix: string, line: string) => {
    if (line.endsWith("\n")) {
      hunkLines.push(prefix + line.slice(0, -1))
      return
    }
    hunkLines.push(prefix + line)
    hunkLines.push("\\ No newline at end of file")
  }

  const flushHunk = (trailing: number) => {
    const oldCount = oldLine - hunkOldStart + trailing
    const newCount = newLine - hunkNewStart + trailing
    const oldStart = oldCount === 0 ? hunkOldStart - 1 : hunkOldStart
    const newStart = newCount === 0 ? hunkNewStart - 1 : hunkNewStart
    out.push(`@@ -${oldStart},${oldCount} +${newStart},${newCount} @@`)
    for (let k = 0; k < hunkLines.length; k++) out.push(hunkLines[k]!)
    hunkOldStart = 0
    hunkNewStart = 0
    hunkLines = []
  }

  for (let i = 0; i < ops.length; i += 3) {
    const kind = ops[i]!
    const start = ops[i + 1]!
    const end = ops[i + 2]!
    const len = end - start

    if (kind === 0) {
      if (hunkOldStart !== 0 && len <= contextLines * 2 && i + 3 < ops.length) {
        for (let k = start; k < end; k++) pushLine(" ", oldLines[k]!)
        oldLine += len
        newLine += len
        continue
      }
      if (hunkOldStart !== 0) {
        const take = Math.min(len, contextLines)
        for (let k = start; k < start + take; k++) pushLine(" ", oldLines[k]!)
        flushHunk(take)
      }
      oldLine += len
      newLine += len
      continue
    }

    if (hunkOldStart === 0) {
      hunkOldStart = oldLine
      hunkNewStart = newLine
      if (i >= 3 && ops[i - 3] === 0) {
        const prevStart = ops[i - 2]!
        const prevEnd = ops[i - 1]!
        const ctxStart = Math.max(prevStart, prevEnd - contextLines)
        const take = prevEnd - ctxStart
        hunkOldStart -= take
        hunkNewStart -= take
        for (let k = ctxStart; k < prevEnd; k++) pushLine(" ", oldLines[k]!)
      }
    }

    if (kind === 1) {
      for (let k = start; k < end; k++) pushLine("-", oldLines[k]!)
      deletions += len
      oldLine += len
      continue
    }

    for (let k = start; k < end; k++) pushLine("+", newLines[k]!)
    additions += len
    newLine += len
  }

  if (hunkOldStart !== 0) flushHunk(0)
  return { file, patch: out.join("\n") + "\n", status, additions, deletions }
}

// A change from or to an empty file is every line added or removed: the patch `structuredPatch` would build, without
// diffing.
function whole(file: string, before: string, after: string, status: typeof FileDiff.Info.Type.status) {
  const header = patchHeader(file)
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
