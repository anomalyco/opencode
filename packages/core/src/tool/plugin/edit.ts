/**
 * Model-facing exact-edit leaf. Relative paths resolve within the active
 * Location. Absolute paths inside that Location are accepted, while explicit
 * absolute external paths retain mutation capability through a separate
 * external_directory approval before edit approval.
 */
export * as EditTool from "./edit.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { Effect, Schema } from "effect"
import { Flag } from "../../flag.js"
import { toolFailure } from "../runtime.js"
import { FileAccess } from "../../file-access.js"
import { FileMutation } from "../../file-mutation.js"
import { FileWrite } from "../../file-write.js"
import { Permission } from "../../permission.js"
import { fileDiff } from "./file-diff.js"

export const name = "edit"

export const Input = Schema.Struct({
  path: Schema.String.annotate({
    description: "File to edit",
  }),
  oldString: Schema.String.annotate({ description: "Exact text to find and replace" }),
  newString: Schema.String.annotate({ description: "Text to replace oldString with (must differ from oldString)" }),
  replaceAll: Schema.optionalKey(Schema.Boolean).annotate({
    description:
      "Whether to replace every occurrence of oldString. When false, oldString must match exactly once. Defaults to false.",
  }),
})

export const Output = Schema.String
export type Output = typeof Output.Type

const crlf = "\r\n"

interface Match {
  readonly start: number
  readonly end: number
}

const nonAscii = /[\u0080-\uFFFF]/

const normalizeForMatch = (value: string) => {
  if (!nonAscii.test(value)) return value
  return value
    .replace(/[‘’‚‛]/g, "'")
    .replace(/[“”„‟]/g, '"')
    .replace(/[‐‑‒–—―−]/g, "-")
    .replace(/[\u00A0\u2002-\u200A\u202F\u205F\u3000]/g, " ")
}

const findOccurrences = (content: string, search: string) => {
  const result: Match[] = []
  let offset = 0
  while ((offset = content.indexOf(search, offset)) !== -1) {
    result.push({ start: offset, end: offset + search.length })
    offset += search.length
  }
  return result
}

const findLineOccurrences = (content: string, search: string) => {
  const trailingNewline = search.endsWith("\n")
  const expected = search.split("\n")
  if (trailingNewline) expected.pop()
  const target = expected.map((line) => normalizeForMatch(line.trimEnd()))
  if (target.length === 0) return []
  const lines: { start: number; end: number; contentEnd: number; newline: boolean; key: string }[] = []
  let start = 0
  while (start < content.length) {
    const nl = content.indexOf("\n", start)
    const newline = nl !== -1
    const textEnd = newline ? nl : content.length
    const end = newline ? nl + 1 : content.length
    const contentEnd = textEnd > start && content.charCodeAt(textEnd - 1) === 13 ? textEnd - 1 : textEnd
    lines.push({
      start,
      end,
      contentEnd,
      newline,
      key: normalizeForMatch(content.slice(start, textEnd).trimEnd()),
    })
    start = end
  }
  const result: Match[] = []
  const lastOffset = target.length - 1
  const limit = lines.length - target.length
  let prevEnd = -1
  for (let index = 0; index <= limit; index++) {
    const first = lines[index]!
    if (prevEnd > first.start) continue
    if (first.key !== target[0]) continue
    const last = lines[index + lastOffset]!
    if (trailingNewline && !last.newline) continue
    if (lastOffset > 0 && last.key !== target[lastOffset]) continue
    let matched = true
    for (let offset = 1; offset < lastOffset; offset++) {
      if (lines[index + offset]!.key !== target[offset]) {
        matched = false
        break
      }
    }
    if (!matched) continue
    const end = trailingNewline ? last.end : last.contentEnd
    result.push({ start: first.start, end })
    prevEnd = end
  }
  return result
}

const hasBareLf = (text: string) => {
  for (let index = text.indexOf("\n"); index !== -1; index = text.indexOf("\n", index + 1)) {
    if (index === 0 || text.charCodeAt(index - 1) !== 13) return true
  }
  return false
}

/** The dominant line ending in text, or fallback when there is none. */
const lineEnding = (text: string, fallback: string) => {
  if (!text.includes(crlf)) return text.includes("\n") ? "\n" : fallback
  const crlfCount = text.split(crlf).length - 1
  const lfCount = text.split("\n").length - 1 - crlfCount
  if (crlfCount === lfCount) return fallback
  return crlfCount > lfCount ? crlf : "\n"
}

/**
 * Joins the replacement's lines with line endings taken from the matched source region. A replacement line that
 * keeps a region line (longest common subsequence, compared like the trailing-whitespace tier) reuses that line's
 * ending; a line that changes in place reuses the ending of the line it replaces; only lines beyond those take
 * `fallback`. Unchanged context inside a match therefore keeps its bytes even in a mixed-ending file, except inside
 * over-cap ranges requiring more than `maxAlignEdits` line edits that have no unique lines to anchor on (which pair
 * positionally).
 */
const withRegionEndings = (region: string, replacement: string, fallback: string) => {
  if (!replacement.includes("\n")) return replacement
  if (!region.includes("\n")) return fallback === "\n" ? replacement : replacement.replaceAll("\n", fallback)
  if (fallback === "\n" && !region.includes(crlf)) return replacement
  if (fallback === crlf && !hasBareLf(region)) return replacement.replaceAll("\n", crlf)
  const before = region.split(/\r?\n/)
  const endings = [...region.matchAll(/\r?\n/g)].map((match) => match[0])
  const after = replacement.split("\n")
  const key = (line: string) => normalizeForMatch(line.trimEnd())
  const source = alignLines(before.map(key), after.map(key))
  return after
    .map((line, index) => {
      if (index === after.length - 1) return line
      const sourceIndex = source[index]
      return line + (sourceIndex === undefined ? fallback : (endings[sourceIndex] ?? fallback))
    })
    .join("")
}

const maxAlignCells = 1_000_000
const maxAlignEdits = 1_000

/** Shortest edit script (Myers) as kept line pairs, or undefined when it needs more than `maxAlignEdits` edits. */
const keptLines = (before: string[], bStart: number, bEnd: number, after: string[], aStart: number, aEnd: number) => {
  const m = bEnd - bStart
  const n = aEnd - aStart
  if (Math.abs(m - n) > maxAlignEdits) return
  const offset = maxAlignEdits + 1
  const furthest = new Int32Array(2 * offset + 1)
  const trace: Int32Array[] = []
  for (let d = 0; d <= maxAlignEdits; d++) {
    trace.push(furthest.slice(offset - d, offset + d + 1))
    for (let k = -d; k <= d; k += 2) {
      const down = k === -d || (k !== d && furthest[offset + k - 1]! < furthest[offset + k + 1]!)
      let x = down ? furthest[offset + k + 1]! : furthest[offset + k - 1]! + 1
      while (x < m && x - k < n && before[bStart + x] === after[aStart + x - k]) x++
      furthest[offset + k] = x
      if (x !== m || x - k !== n) continue
      const pairs: { before: number; after: number }[] = []
      let cx = m
      let cy = n
      for (let step = trace.length - 1; step >= 0; step--) {
        const ck = cx - cy
        const row = trace[step]!
        const stepDown = step > 0 && (ck === -step || (ck !== step && row[ck - 1 + step]! < row[ck + 1 + step]!))
        const fromK = stepDown ? ck + 1 : ck - 1
        const fromX = step === 0 ? 0 : row[fromK + step]!
        const fromY = step === 0 ? 0 : fromX - fromK
        while (cx > fromX && cy > fromY) pairs.push({ before: bStart + --cx, after: aStart + --cy })
        cx = fromX
        cy = fromY
      }
      return pairs.reverse()
    }
  }
}

/**
 * Longest increasing subsequence of lines that appear exactly once in `before[bStart..bEnd)` and once in
 * `after[aStart..aEnd)`, used to split over-cap ranges without shifting unchanged context.
 */
const uniqueAnchors = (
  before: string[],
  bStart: number,
  bEnd: number,
  after: string[],
  aStart: number,
  aEnd: number,
) => {
  const beforeIndex = new Map<string, number>()
  for (let i = bStart; i < bEnd; i++) {
    const line = before[i]!
    beforeIndex.set(line, beforeIndex.has(line) ? -1 : i)
  }
  const afterIndex = new Map<string, number>()
  for (let j = aStart; j < aEnd; j++) {
    const line = after[j]!
    afterIndex.set(line, afterIndex.has(line) ? -1 : j)
  }
  const pairBefore: number[] = []
  const pairAfter: number[] = []
  for (let j = aStart; j < aEnd; j++) {
    const line = after[j]!
    if (afterIndex.get(line) !== j) continue
    const i = beforeIndex.get(line)
    if (i === undefined || i === -1) continue
    pairBefore.push(i)
    pairAfter.push(j)
  }
  if (pairBefore.length === 0) return []
  const tails: number[] = []
  const prev = new Int32Array(pairBefore.length).fill(-1)
  for (let k = 0; k < pairBefore.length; k++) {
    const value = pairBefore[k]!
    let lo = 0
    let hi = tails.length
    while (lo < hi) {
      const mid = (lo + hi) >> 1
      if (pairBefore[tails[mid]!]! < value) {
        lo = mid + 1
        continue
      }
      hi = mid
    }
    if (lo > 0) prev[k] = tails[lo - 1]!
    tails[lo] = k
  }
  const anchors: { before: number; after: number }[] = []
  for (let k = tails[tails.length - 1]!; k !== -1; k = prev[k]!) {
    anchors.push({ before: pairBefore[k]!, after: pairAfter[k]! })
  }
  anchors.reverse()
  return anchors
}

/**
 * For each line of `after`, the index of the `before` line it keeps (longest common subsequence) or, between kept
 * lines, the line it takes the place of; undefined for lines with no counterpart. Trims shared prefix and suffix lines
 * first; ranges exceeding `maxAlignCells` try a Myers diff capped at `maxAlignEdits`, then split on lines unique to
 * both sides, falling back to positional pairing only inside remaining over-cap gaps with no unique anchors.
 */
const alignLines = (before: string[], after: string[]) => {
  const result = Array<number | undefined>(after.length).fill(undefined)
  const stack: { bStart: number; bEnd: number; aStart: number; aEnd: number }[] = [
    { bStart: 0, bEnd: before.length, aStart: 0, aEnd: after.length },
  ]
  while (stack.length > 0) {
    const range = stack.pop()!
    let bStart = range.bStart
    let bEnd = range.bEnd
    let aStart = range.aStart
    let aEnd = range.aEnd
    while (bStart < bEnd && aStart < aEnd && before[bStart] === after[aStart]) {
      result[aStart++] = bStart++
    }
    while (bStart < bEnd && aStart < aEnd && before[bEnd - 1] === after[aEnd - 1]) {
      result[--aEnd] = --bEnd
    }
    const m = bEnd - bStart
    const n = aEnd - aStart
    if (m === 0 || n === 0) continue
    const width = n + 1
    if ((m + 1) * width > maxAlignCells) {
      const anchors =
        keptLines(before, bStart, bEnd, after, aStart, aEnd) ?? uniqueAnchors(before, bStart, bEnd, after, aStart, aEnd)
      if (anchors.length === 0) {
        const shared = Math.min(m, n)
        for (let k = 0; k < shared; k++) result[aStart + k] = bStart + k
        continue
      }
      let prevB = bStart
      let prevA = aStart
      for (const anchor of anchors) {
        result[anchor.after] = anchor.before
        if (prevB < anchor.before && prevA < anchor.after) {
          stack.push({ bStart: prevB, bEnd: anchor.before, aStart: prevA, aEnd: anchor.after })
        }
        prevB = anchor.before + 1
        prevA = anchor.after + 1
      }
      if (prevB < bEnd && prevA < aEnd) {
        stack.push({ bStart: prevB, bEnd, aStart: prevA, aEnd })
      }
      continue
    }
    const table = new Uint32Array((m + 1) * width)
    for (let i = m - 1; i >= 0; i--)
      for (let j = n - 1; j >= 0; j--)
        table[i * width + j] =
          before[bStart + i] === after[aStart + j]
            ? table[(i + 1) * width + j + 1] + 1
            : Math.max(table[(i + 1) * width + j], table[i * width + j + 1])
    const gap = { before: [] as number[], after: [] as number[] }
    const flush = () => {
      gap.after.forEach((j, k) => (result[j] = gap.before[k]))
      gap.before = []
      gap.after = []
    }
    let i = 0
    let j = 0
    while (i < m && j < n) {
      if (before[bStart + i] === after[aStart + j]) {
        flush()
        result[aStart + j++] = bStart + i++
        continue
      }
      if (table[(i + 1) * width + j] >= table[i * width + j + 1]) {
        gap.before.push(bStart + i++)
        continue
      }
      gap.after.push(aStart + j++)
    }
    while (i < m) gap.before.push(bStart + i++)
    while (j < n) gap.after.push(aStart + j++)
    flush()
  }
  return result
}

/**
 * Matches against the LF view Read shows the model, then maps offsets back to the source, so CRLF and mixed line
 * endings neither block matches nor leak into untouched regions.
 */
const matchView = (source: string, oldString: string, newString: string) => {
  const hasCr = source.includes("\r")
  const view = hasCr ? source.replaceAll(crlf, "\n") : source
  const search = oldString.replaceAll(crlf, "\n")
  const replacement = newString.replaceAll(crlf, "\n")
  const exact = findOccurrences(view, search)
  // These one-to-one mappings preserve offsets into the LF view.
  const unicode = exact.length > 0 ? [] : findOccurrences(normalizeForMatch(view), normalizeForMatch(search))
  const trailing = exact.length > 0 || unicode.length > 0 ? [] : findLineOccurrences(view, search)
  const found = exact.length > 0 ? exact : unicode.length > 0 ? unicode : trailing
  if (!hasCr) {
    return {
      matches: found,
      replace: () => replacement,
    }
  }
  const removed = [...source.matchAll(/\r\n/g)].map((match, index) => match.index - index)
  const fileEnding = lineEnding(source, "\n")
  return {
    matches: found.map((match) => ({
      start: match.start + countBefore(removed, match.start),
      end: match.end + countBefore(removed, match.end),
    })),
    replace: (match: Match) => {
      const region = source.slice(match.start, match.end)
      return withRegionEndings(region, replacement, lineEnding(region, fileEnding))
    },
  }
}

const hintLines = 12
const hintContextBefore = 3
const hintLineLength = 200
const hintScanLines = 20_000
const hintMinSimilarity = 0.6
const maxShownMatches = 5
const matchSnippetLength = 120

const formatHintLines = (lines: string[], from: number, to: number) =>
  [
    "The closest lines in the file:",
    ...lines
      .slice(from, to)
      .map(
        (line, index) =>
          `${from + index + 1}: ${line.length > hintLineLength ? `${line.slice(0, hintLineLength)}…` : line}`,
      ),
  ].join("\n")

const bigrams = (text: string) => {
  const counts = new Map<string, number>()
  for (let index = 0; index < text.length - 1; index++) {
    const pair = text.slice(index, index + 2)
    counts.set(pair, (counts.get(pair) ?? 0) + 1)
  }
  return counts
}

const diceSimilarity = (needle: Map<string, number>, needleCount: number, candidate: string) => {
  const candidateCount = candidate.length - 1
  if (needleCount <= 0 || candidateCount <= 0) return 0
  const seen = new Map<string, number>()
  let shared = 0
  for (let index = 0; index < candidateCount; index++) {
    const pair = candidate.slice(index, index + 2)
    const available = needle.get(pair)
    if (!available) continue
    const used = seen.get(pair) ?? 0
    if (used < available) {
      shared++
      seen.set(pair, used + 1)
    }
  }
  return (2 * shared) / (needleCount + candidateCount)
}

const shortMissHint = (lines: string[], search: string[], key: (line: string) => string) => {
  const trimmed = search.at(-1) === "" ? search.slice(0, -1) : search
  if (trimmed.length === 0 || trimmed.length > 3) return
  const needle = trimmed.map(key).join(" ").trim()
  if (needle.length < 6 || needle.length > 400 || !/[\p{L}\p{N}]/u.test(needle)) return
  const needleBigrams = bigrams(needle)
  const needleCount = needle.length - 1
  const limit = Math.min(lines.length, hintScanLines) - trimmed.length + 1
  let bestIndex = -1
  let bestScore = hintMinSimilarity
  for (let index = 0; index < limit; index++) {
    const candidate =
      trimmed.length === 1
        ? key(lines[index]!)
        : lines
            .slice(index, index + trimmed.length)
            .map(key)
            .join(" ")
            .trim()
    if (candidate.length === 0 || candidate.length > 400) continue
    const ratio = candidate.length / needle.length
    if (ratio < 0.4 || ratio > 2.5) continue
    const score = diceSimilarity(needleBigrams, needleCount, candidate)
    if (score >= bestScore && (bestIndex === -1 || score > bestScore)) {
      bestScore = score
      bestIndex = index
    }
  }
  if (bestIndex === -1) return
  return formatHintLines(lines, bestIndex, bestIndex + trimmed.length)
}

const matchHint = (source: string, matches: Match[]) => {
  const starts = [0]
  for (let index = source.indexOf("\n"); index !== -1; index = source.indexOf("\n", index + 1)) {
    starts.push(index + 1)
  }
  const counts = new Map<number, number>()
  for (const match of matches) {
    let offset = match.start
    while (offset < match.end && (source[offset] === "\r" || source[offset] === "\n")) offset++
    const anchor = offset < match.end ? offset : match.start
    const lineIndex = countBefore(starts, anchor + 1) - 1
    counts.set(lineIndex, (counts.get(lineIndex) ?? 0) + 1)
  }
  const entries = [...counts]
  const shown = entries.slice(0, maxShownMatches).map(([lineIndex, count]) => {
    const lineStart = starts[lineIndex]!
    const next = starts[lineIndex + 1]
    const lineEnd = next === undefined ? source.length : next - 1
    const raw = source.slice(lineStart, lineEnd).replace(/\r$/, "").trim()
    const snippet = raw.length > matchSnippetLength ? `${raw.slice(0, matchSnippetLength)}…` : raw
    const suffix = count > 1 ? ` (${count} matches)` : ""
    return `${lineIndex + 1}: ${snippet}${suffix}`
  })
  const remaining = entries.length - maxShownMatches
  if (remaining > 0) shown.push(`... and ${remaining} more ${remaining === 1 ? "line" : "lines"}`)
  return ["Matches:", ...shown].join("\n")
}

/**
 * A short hint for an oldString miss, so the next attempt can succeed without rereading the file: newString is
 * already there (often an edit that already applied), or the lines closest to oldString, numbered like Read output.
 * Lines vote for where oldString starts when they match ignoring all whitespace; at least half must agree. The window
 * stays within the non-blank search span (so blank-line padding cannot reveal trailing lines) and centers on the
 * first differing line when the span exceeds `hintLines`. Short 1-to-3-line misses fall back to bigram similarity.
 */
const missHint = (source: string, oldString: string, newString: string) => {
  const view = source.replaceAll(crlf, "\n")
  const replacement = newString.replaceAll(crlf, "\n")
  if (replacement.trim().length >= 20 && normalizeForMatch(view).includes(normalizeForMatch(replacement)))
    return "newString is already in the file, so this edit may already be applied."
  const key = (line: string) => normalizeForMatch(line).replace(/\s+/g, " ").trim()
  const distinct = (line: string) => /[\p{L}\p{N}]/u.test(line)
  const lines = view.split("\n")
  const search = oldString.replaceAll(crlf, "\n").split("\n")
  const positions = new Map<string, number[]>()
  lines.forEach((line, index) => {
    const value = key(line)
    if (!distinct(value)) return
    const found = positions.get(value)
    if (found) found.push(index)
    else positions.set(value, [index])
  })
  const votes = new Map<number, number>()
  const wanted = search.filter((line, offset) => {
    const value = key(line)
    if (!distinct(value)) return false
    for (const index of positions.get(value) ?? []) votes.set(index - offset, (votes.get(index - offset) ?? 0) + 1)
    return true
  }).length
  const [start, count] = [...votes].reduce((best, vote) => (vote[1] > best[1] ? vote : best), [0, 0])
  if (count === 0 || count * 2 < wanted) return shortMissHint(lines, search, key)
  const firstNonBlank = search.findIndex((line) => key(line) !== "")
  const lastNonBlank = search.findLastIndex((line) => key(line) !== "")
  if (firstNonBlank === -1 || lastNonBlank === -1) return
  const spanFrom = Math.max(0, start + firstNonBlank)
  const spanTo = Math.min(lines.length, start + lastNonBlank + 1)
  if (spanFrom >= spanTo) return
  let firstDiff = -1
  for (let offset = firstNonBlank; offset <= lastNonBlank; offset++) {
    const index = start + offset
    if (index < 0 || index >= lines.length) {
      firstDiff = Math.min(Math.max(index, spanFrom), spanTo - 1)
      break
    }
    if (normalizeForMatch(lines[index]!.trimEnd()) !== normalizeForMatch(search[offset]!.trimEnd())) {
      firstDiff = index
      break
    }
  }
  const focus = firstDiff === -1 ? spanFrom : firstDiff
  const from =
    spanTo - spanFrom <= hintLines
      ? spanFrom
      : Math.max(spanFrom, Math.min(focus - hintContextBefore, spanTo - hintLines))
  const to = Math.min(spanTo, from + hintLines)
  return formatHintLines(lines, from, to)
}

/** Number of sorted positions strictly before offset. */
const countBefore = (positions: number[], offset: number) => {
  let low = 0
  let high = positions.length
  while (low < high) {
    const middle = (low + high) >> 1
    if (positions[middle] < offset) low = middle + 1
    else high = middle
  }
  return low
}

/** Deferred edit behavior and UX integrations remain visible at the model-facing seam. */
// TODO: Publish watcher/file-edit events after watcher integration exists.
// TODO: Add snapshots / undo after design exists.
// TODO: Add LSP notification and diagnostics after LSP runtime exists.

export const Plugin = {
  id: "opencode.tool.edit",
  effect: Effect.fn("EditTool.Plugin")(function* (ctx: Context) {
    const fileMutation = yield* FileMutation.Service
    const fileWrite = yield* FileWrite.Service
    const permission = yield* Permission.Service
    const flags = yield* Flag.Service

    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name,
          options: flags.current().full_codemode.enabled
            ? {
                codemode: {
                  pinned: true,
                  description:
                    "Edit a file by replacing `oldString` with `newString` (must differ). Preserve exact indentation without line-number prefixes. Use `\\n` for line breaks; existing LF/CRLF endings are preserved unless `oldString` and `newString` differ only in `\\r`. `oldString` must match once unless `replaceAll` is true; add context to disambiguate. Concurrent edits to the same file are serialized, so non-overlapping edits can run in parallel.",
                },
                permission: "edit",
              }
            : { codemode: false, permission: "edit" },
          description:
            "Edit the contents of a file by finding and replacing exact text. When editing text from Read output, preserve the exact indentation (tabs or spaces) and omit the line-number prefix, such as `1: `. Never include the prefix in oldString or newString. Write line breaks as \\n; the file's existing CRLF or LF line endings are matched and preserved. To change line endings themselves, make oldString and newString differ only in \\r; that edit applies to the exact bytes. If there is no exact match, the edit retries while ignoring typographic quote, dash, and space variants, then trailing whitespace on each line. The edit fails if oldString is not found. By default, oldString must identify a UNIQUE location. Multiple matches FAIL unless replaceAll is true. Add more surrounding context to disambiguate, or set replaceAll to true to replace every occurrence. Use replaceAll when the change should apply to every occurrence, such as renaming a variable. Concurrent edits to the same file are serialized, so non-overlapping edits can run in parallel.",
          input: Input,
          output: Output,
          execute: (input, context) => {
            return Effect.gen(function* () {
              if (input.oldString === input.newString) {
                return yield* new ToolFailure({
                  message: `No changes to apply to ${input.path}: oldString and newString are identical.`,
                })
              }
              if (input.oldString === "") {
                return yield* new ToolFailure({
                  message: `oldString must not be empty in ${input.path}. Use write to create or overwrite a file.`,
                })
              }

              const target = yield* fileWrite.target(input.path, context)

              const original = yield* FileMutation.readEditableText(target.environment.files, target.absolute).pipe(
                Effect.catchTag("Environment.NotFound", () =>
                  Effect.fail(new ToolFailure({ message: `File not found: ${input.path}` })),
                ),
                Effect.catchTag("FileMutation.InvalidUtf8Error", (error) =>
                  Effect.fail(new ToolFailure({ message: `Unable to edit ${input.path}: ${error.message}` })),
                ),
                Effect.catchTag("Environment.WrongKind", (error) =>
                  error.actual === "directory"
                    ? Effect.fail(new ToolFailure({ message: `Path is a directory, not a file: ${input.path}` }))
                    : Effect.fail(new ToolFailure({ message: `Unable to edit ${input.path}`, error })),
                ),
              )
              const source = original.text
              // Strings that differ only in \r ask to change line endings themselves, so they apply to the exact
              // bytes. Every other edit matches the LF view Read shows the model and keeps the file's endings.
              const endingsOnly = input.oldString.replaceAll("\r", "") === input.newString.replaceAll("\r", "")
              const { matches, replace } = endingsOnly
                ? { matches: findOccurrences(source, input.oldString), replace: () => input.newString }
                : matchView(source, input.oldString, input.newString)
              const replacements = matches.length
              const selected = input.replaceAll === true ? matches : matches.slice(0, 1)
              const replaced = [
                ...selected.flatMap((match, index) => [
                  source.slice(selected[index - 1]?.end ?? 0, match.start),
                  replace(match),
                ]),
                source.slice(selected.at(-1)?.end ?? 0),
              ].join("")
              const preview =
                replacements > 0 && (replacements === 1 || input.replaceAll === true)
                  ? fileDiff(target.resource, source, replaced)
                  : undefined
              yield* fileWrite.authorize(target, context, preview)
              if (replacements === 0) {
                // The hint shows file contents, so only when reading this file is already allowed.
                const readable = yield* permission.allows(
                  {
                    action: "read",
                    resources: [target.resource],
                    save: ["*"],
                    ...Permission.invocation(context),
                  },
                  { aliases: FileAccess.aliases([target]) },
                )
                const hint = readable ? missHint(source, input.oldString, input.newString) : undefined
                return yield* new ToolFailure({
                  message: `Could not find oldString in ${input.path}. It must match exactly, including whitespace and indentation.${hint ? `\n\n${hint}` : ""}`,
                })
              }
              if (replacements > 1 && input.replaceAll !== true) {
                // Match snippets show file contents, so only when reading this file is already allowed.
                const readable = yield* permission.allows(
                  {
                    action: "read",
                    resources: [target.resource],
                    save: ["*"],
                    ...Permission.invocation(context),
                  },
                  { aliases: FileAccess.aliases([target]) },
                )
                const hint = readable ? matchHint(source, matches) : undefined
                return yield* new ToolFailure({
                  message: `Found ${replacements} matches for oldString in ${input.path}, but expected exactly one. Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence.${hint ? `\n\n${hint}` : ""}`,
                })
              }
              if (replaced === source) {
                return yield* new ToolFailure({
                  message: endingsOnly
                    ? `No changes to apply: ${input.path} already has those line endings.`
                    : `No changes to apply: the edit leaves ${input.path} unchanged. Line endings follow the file; to change them, write \\r explicitly in oldString or newString.`,
                })
              }
              const result = yield* fileWrite.commit(target, replaced)
              const formatted =
                result.formatted ?? (yield* FileMutation.readText(target.environment.files, target.absolute)).text
              const diff =
                preview && result.resource === target.resource && formatted === replaced
                  ? preview
                  : fileDiff(result.resource, source, formatted)
              return {
                output: `Edited ${result.resource} (${replacements} replacement${replacements === 1 ? "" : "s"})`,
                metadata: { files: [diff] },
              }
            }).pipe(fileMutation.withLock([input.path]), Effect.mapError(toolFailure(`Unable to edit ${input.path}`)))
          },
        }),
      )
      .pipe(Effect.orDie)
  }),
}
