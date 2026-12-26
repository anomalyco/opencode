import { diffChars, diffWordsWithSpace, parsePatch } from "diff"

export type Emphasis = "word" | "char"
export type Side = "added" | "removed"

export type IntraLineRange = {
  /** Zero-based line index in the pane, in the order the pane draws lines. */
  line: number
  /** UTF-16 offsets within that line. */
  start: number
  end: number
  side: Side
}

export type IntraLinePane = {
  /** Every line the pane draws, in order, so a line index can be translated back to a content offset. */
  lines: string[]
  ranges: IntraLineRange[]
}

export type IntraLinePatch = {
  /** The single stream a unified diff draws. */
  unified: IntraLinePane
  /** The removed side of a split diff. */
  left: IntraLinePane
  /** The added side of a split diff. */
  right: IntraLinePane
}

// Character diffs are quadratic in line length. Real edits never reach these, and minified files should stay cheap.
const MAX_LINE = { word: 2000, char: 600 }
const MAX_RANGES = 4000

/**
 * Finds the characters that actually changed inside paired removed and added lines.
 *
 * Line pairing mirrors the diff renderer: a hunk is a stream of context lines and change blocks, and a change block
 * pairs its n-th removed line with its n-th added line. Unequal sides leave the extra lines whole-line only, because
 * there is no counterpart to compare against.
 */
export function intraLineRanges(patch: string, emphasis: Emphasis): IntraLinePatch {
  const unified = pane()
  const left = pane()
  const right = pane()

  const parsed = parsePatch(patch)[0]
  if (!parsed) return { unified, left, right }

  for (const hunk of parsed.hunks) {
    let index = 0
    while (index < hunk.lines.length) {
      const line = hunk.lines[index]
      const marker = line[0] ?? " "

      if (marker === "\\") {
        index++
        continue
      }

      if (marker === " ") {
        const content = line.slice(1)
        unified.lines.push(content)
        left.lines.push(content)
        right.lines.push(content)
        index++
        continue
      }

      const removes: { content: string; unifiedLine: number }[] = []
      const adds: { content: string; unifiedLine: number }[] = []
      while (index < hunk.lines.length) {
        const current = hunk.lines[index]
        const kind = current[0] ?? " "
        if (kind === " " || kind === "\\") break
        const content = current.slice(1)
        if (kind === "-") {
          removes.push({ content, unifiedLine: unified.lines.length })
          unified.lines.push(content)
        } else if (kind === "+") {
          adds.push({ content, unifiedLine: unified.lines.length })
          unified.lines.push(content)
        }
        index++
      }

      const rows = Math.max(removes.length, adds.length)
      for (let row = 0; row < rows; row++) {
        const removed = removes[row]
        const added = adds[row]
        const pair = removed && added ? pairRanges(removed.content, added.content, emphasis) : undefined

        const leftLine = left.lines.length
        const rightLine = right.lines.length
        left.lines.push(removed?.content ?? "")
        right.lines.push(added?.content ?? "")

        if (removed && pair) {
          push(unified.ranges, removed.unifiedLine, pair.removed, "removed")
          push(left.ranges, leftLine, pair.removed, "removed")
        }
        if (added && pair) {
          push(unified.ranges, added.unifiedLine, pair.added, "added")
          push(right.ranges, rightLine, pair.added, "added")
        }
      }
    }
  }

  return { unified, left, right }
}

function pane(): IntraLinePane {
  return { lines: [], ranges: [] }
}

function pairRanges(removed: string, added: string, emphasis: Emphasis) {
  if (removed === added) return
  if (removed.length > MAX_LINE[emphasis] || added.length > MAX_LINE[emphasis]) return

  const parts = emphasis === "char" ? diffChars(removed, added) : diffWordsWithSpace(removed, added)
  const removedRanges: [number, number][] = []
  const addedRanges: [number, number][] = []
  let removedOffset = 0
  let addedOffset = 0

  for (const part of parts) {
    const length = part.value.length
    if (part.added) {
      if (!blank(part.value, emphasis)) addedRanges.push(bounds(added, addedOffset, addedOffset + length))
      addedOffset += length
      continue
    }
    if (part.removed) {
      if (!blank(part.value, emphasis)) removedRanges.push(bounds(removed, removedOffset, removedOffset + length))
      removedOffset += length
      continue
    }
    removedOffset += length
    addedOffset += length
  }

  return { removed: merge(removedRanges), added: merge(addedRanges) }
}

// Word mode skips whitespace-only changes: tinting a bare space reads as a gap, not an edit.
function blank(value: string, emphasis: Emphasis) {
  return emphasis === "word" && value.trim().length === 0
}

// A range that starts or ends between surrogate halves would render two replacement glyphs instead of one character.
function bounds(text: string, start: number, end: number): [number, number] {
  const nextStart = start > 0 && isLowSurrogate(text.charCodeAt(start)) ? start - 1 : start
  const nextEnd = end < text.length && isHighSurrogate(text.charCodeAt(end - 1)) ? end + 1 : end
  return [nextStart, nextEnd]
}

function isHighSurrogate(code: number) {
  return code >= 0xd800 && code <= 0xdbff
}

function isLowSurrogate(code: number) {
  return code >= 0xdc00 && code <= 0xdfff
}

function merge(ranges: [number, number][]) {
  const merged: [number, number][] = []
  for (const range of ranges) {
    const previous = merged.at(-1)
    if (previous && previous[1] >= range[0]) previous[1] = Math.max(previous[1], range[1])
    else merged.push(range)
  }
  return merged
}

function push(ranges: IntraLineRange[], line: number, lineRanges: [number, number][], side: Side) {
  for (const range of lineRanges) {
    if (ranges.length >= MAX_RANGES) return
    ranges.push({ line, start: range[0], end: range[1], side })
  }
}
