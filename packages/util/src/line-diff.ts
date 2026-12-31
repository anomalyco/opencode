export * as LineDiff from "./line-diff.js"

import { diffArrays, structuredPatch, type StructuredPatch, type StructuredPatchHunk } from "diff"

// The edits jsdiff may search for. Its search costs time quadratic in this; 4,000 is a few hundred milliseconds.
const BUDGET = 4000
const GAP_BUDGET = 200
const CONTEXT = 4

type Row = readonly [sign: " " | "-" | "+", line: string]

/**
 * jsdiff's `structuredPatch` with bounded work, so a large rewrite cannot block the event loop. The bound counts
 * edits rather than time, so the same texts always give the same hunks. `undefined` when the bound is exceeded.
 */
export function exact(
  file: string,
  before: string,
  after: string,
  options: { readonly context?: number; readonly budget?: number } = {},
): StructuredPatch | undefined {
  const budget = options.budget ?? BUDGET
  return structuredPatch(file, file, before, after, undefined, undefined, {
    context: options.context ?? CONTEXT,
    maxEditLength: budget + unshared(before, after, budget),
  })
}

/** `exact`, or past its bound a valid but possibly longer diff aligned on lines that occur once in each text. */
export function bounded(file: string, before: string, after: string, budget = BUDGET): StructuredPatch {
  return (
    exact(file, before, after, { budget }) ?? {
      oldFileName: file,
      newFileName: file,
      oldHeader: undefined,
      newHeader: undefined,
      hunks: toHunks(anchored(split(before), split(after), budget)),
    }
  )
}

const split = (text: string) => text.match(/[^\n]*\n|[^\n]+$/g) ?? []

// jsdiff drops lines that occur on one side only after the common prefix, without searching, but still charges each
// against `maxEditLength`. Adding them back leaves the whole budget for the search.
function unshared(before: string, after: string, budget: number) {
  let total = 2
  for (const text of [before, after])
    for (let index = text.indexOf("\n"); index !== -1 && total <= budget; index = text.indexOf("\n", index + 1)) total++
  if (total <= budget) return 0
  const old = split(before)
  const next = split(after)
  let prefix = 0
  while (prefix < old.length && prefix < next.length && old[prefix] === next[prefix]) prefix++
  const oldRest = old.slice(prefix)
  const nextRest = next.slice(prefix)
  const inOld = new Set(oldRest)
  const inNext = new Set(nextRest)
  return oldRest.filter((line) => !inNext.has(line)).length + nextRest.filter((line) => !inOld.has(line)).length
}

function anchored(old: string[], next: string[], budget: number) {
  const rows: Row[] = []
  let remaining = budget
  let from = 0
  let to = 0
  for (const [oldEnd, nextEnd] of [...anchors(old, next), [old.length, next.length] as const]) {
    for (; from < oldEnd && to < nextEnd && old[from] === next[to]; from++, to++) rows.push([" ", old[from]])
    let oldStop = oldEnd
    let nextStop = nextEnd
    while (oldStop > from && nextStop > to && old[oldStop - 1] === next[nextStop - 1]) {
      oldStop--
      nextStop--
    }
    const limit = Math.min(GAP_BUDGET, remaining)
    const searchable = oldStop > from && nextStop > to && limit > 0
    const gap = searchable
      ? diffArrays(old.slice(from, oldStop), next.slice(to, nextStop), { maxEditLength: limit })
      : undefined
    if (gap)
      for (const change of gap) {
        if (change.added || change.removed) remaining -= change.count
        for (const line of change.value) rows.push([change.added ? "+" : change.removed ? "-" : " ", line])
      }
    if (!gap) {
      if (searchable) remaining -= limit
      for (let index = from; index < oldStop; index++) rows.push(["-", old[index]])
      for (let index = to; index < nextStop; index++) rows.push(["+", next[index]])
    }
    for (let index = oldStop; index < Math.min(oldEnd + 1, old.length); index++) rows.push([" ", old[index]])
    from = oldEnd + 1
    to = nextEnd + 1
  }
  return rows
}

// Positions of lines found exactly once in each text, keeping the longest run that stays in order.
function anchors(old: string[], next: string[]) {
  const positions = (lines: string[]) => {
    const found = new Map<string, number>()
    lines.forEach((line, index) => found.set(line, found.has(line) ? -1 : index))
    return found
  }
  const inOld = positions(old)
  const inNext = positions(next)
  const pairs = old.flatMap((line, index) => {
    const match = inNext.get(line) ?? -1
    return inOld.get(line) === index && match >= 0 ? [[index, match] as const] : []
  })
  const tails: number[] = []
  const previous: number[] = []
  pairs.forEach(([, match], index) => {
    let low = 0
    let high = tails.length
    while (low < high) {
      const middle = (low + high) >> 1
      if (pairs[tails[middle]][1] < match) low = middle + 1
      else high = middle
    }
    previous[index] = low > 0 ? tails[low - 1] : -1
    tails[low] = index
  })
  const chain: (readonly [number, number])[] = []
  for (let index = tails.at(-1) ?? -1; index >= 0; index = previous[index]) chain.push(pairs[index])
  return chain.reverse()
}

// Groups rows into hunks the way jsdiff does.
function toHunks(rows: Row[]) {
  const hunks: StructuredPatchHunk[] = []
  const olds = [0]
  const nexts = [0]
  for (const [sign] of rows) {
    olds.push(olds[olds.length - 1] + (sign === "+" ? 0 : 1))
    nexts.push(nexts[nexts.length - 1] + (sign === "-" ? 0 : 1))
  }
  let index = 0
  while (index < rows.length) {
    if (rows[index][0] === " ") {
      index++
      continue
    }
    const start = Math.max(0, index - CONTEXT)
    let last = index
    for (; index < rows.length && index - last <= 2 * CONTEXT + 1; index++) if (rows[index][0] !== " ") last = index
    const end = Math.min(rows.length, last + CONTEXT + 1)
    hunks.push({
      oldStart: olds[start] + 1,
      oldLines: olds[end] - olds[start],
      newStart: nexts[start] + 1,
      newLines: nexts[end] - nexts[start],
      lines: rows
        .slice(start, end)
        .flatMap(([sign, line]) =>
          line.endsWith("\n") ? [sign + line.slice(0, -1)] : [sign + line, "\\ No newline at end of file"],
        ),
    })
    index = end
  }
  return hunks
}
