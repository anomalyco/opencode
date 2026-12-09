/**
 * Three-way merge of one piece of text (a doc block's Markdown), diff3-style over word tokens:
 * a run of letters or digits is one token, as is each run of spaces and each other character
 * (and each Han, Hiragana or Katakana character, which run on without spaces). Each side's
 * changes are hunks over base's tokens; hunks of the two sides that overlap (or two insertions
 * at one spot) must be identical, else the text conflicts; so must hunks that touch end to start
 * (typing right after a word the other side replaced is an edit of that word). Words are kept
 * apart by their space tokens, so edits to different words, even neighbours, both land: two
 * people typing in different sentences of one paragraph both keep their words, and two people
 * rewriting the same word do not get a blend of letters.
 *
 * Bounded: past `MAX_TEXT_CELLS` cells of the alignment table it gives up (`null`), and the
 * caller treats the block as one unit.
 */

/** Above this many cells of one side's token alignment, the text is not merged inside. */
export const MAX_TEXT_CELLS = 4_000_000

const TOKEN = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]|[\p{L}\p{N}\p{M}_]+|\s+|[\s\S]/gu

export function textTokens(text: string): string[] {
  return text.match(TOKEN) ?? []
}

/** Base tokens `start`..`end` replaced by `tokens` (an insertion when start === end). */
type TextHunk = { start: number; end: number; tokens: string[] }

export type TextMerge =
  | { ok: true; text: string }
  /** `ranges`: the clashing base character ranges, `[start, end)`. */
  | { ok: false; ranges: Array<[number, number]> }

export function mergeText(base: string, mine: string, theirs: string): TextMerge | null {
  if (mine === base || mine === theirs) return { ok: true, text: theirs }
  if (theirs === base) return { ok: true, text: mine }
  const b = textTokens(base)
  const mh = textHunks(b, textTokens(mine))
  const th = textHunks(b, textTokens(theirs))
  if (!mh || !th) return null
  type Sided = TextHunk & { side: 0 | 1 }
  const all: Sided[] = [...mh.map((h) => ({ ...h, side: 0 as const })), ...th.map((h) => ({ ...h, side: 1 as const }))]
  all.sort((x, y) => x.start - y.start || x.end - x.start - (y.end - y.start) || x.side - y.side)
  const runs: Sided[][] = []
  for (const h of all) {
    const run = runs[runs.length - 1]
    if (run && run.some((other) => overlaps(h, other))) run.push(h)
    else runs.push([h])
  }
  const offsets = [0]
  for (const token of b) offsets.push(offsets[offsets.length - 1]! + token.length)
  const chosen: TextHunk[] = []
  const ranges: Array<[number, number]> = []
  for (const run of runs) {
    const m = run.filter((h) => h.side === 0)
    const t = run.filter((h) => h.side === 1)
    if (m.length === 0 || t.length === 0 || (m.length === t.length && m.every((h, i) => sameHunk(h, t[i]!)))) {
      chosen.push(...(m.length ? m : t))
      continue
    }
    const start = Math.min(...run.map((h) => h.start))
    const end = Math.max(...run.map((h) => h.end))
    ranges.push([offsets[start]!, offsets[end]!])
  }
  if (ranges.length) return { ok: false, ranges }
  chosen.sort((x, y) => x.start - y.start || x.end - x.start - (y.end - y.start))
  let out = ''
  let pos = 0
  for (const h of chosen) {
    out += b.slice(pos, Math.max(pos, h.start)).join('') + h.tokens.join('')
    pos = Math.max(pos, h.end)
  }
  return { ok: true, text: out + b.slice(pos).join('') }
}

/** Overlapping or touching: an insertion at the edge of the other side's replaced word is that word's edit too. */
function overlaps(a: TextHunk, b: TextHunk): boolean {
  return a.start <= b.end && b.start <= a.end
}

const sameHunk = (a: TextHunk, b: TextHunk) =>
  a.start === b.start && a.end === b.end && a.tokens.length === b.tokens.length && a.tokens.every((token, i) => token === b.tokens[i])

/** The hunks turning `base` into `side` (longest common subsequence of tokens), or null past the cap. */
function textHunks(base: string[], side: string[]): TextHunk[] | null {
  let prefix = 0
  while (prefix < base.length && prefix < side.length && base[prefix] === side[prefix]) prefix += 1
  let suffix = 0
  while (suffix < base.length - prefix && suffix < side.length - prefix && base[base.length - 1 - suffix] === side[side.length - 1 - suffix])
    suffix += 1
  const rows = base.length - prefix - suffix
  const cols = side.length - prefix - suffix
  if (rows === 0 && cols === 0) return []
  if ((rows + 1) * (cols + 1) > MAX_TEXT_CELLS) return null
  const width = cols + 1
  const lcs = new Uint32Array((rows + 1) * width)
  for (let i = rows - 1; i >= 0; i -= 1)
    for (let j = cols - 1; j >= 0; j -= 1)
      lcs[i * width + j] =
        base[prefix + i] === side[prefix + j] ? lcs[(i + 1) * width + j + 1]! + 1 : Math.max(lcs[(i + 1) * width + j]!, lcs[i * width + j + 1]!)
  const out: TextHunk[] = []
  let i = 0
  let j = 0
  let [hi, hj] = [0, 0]
  const flush = () => {
    if (i > hi || j > hj) out.push({ start: prefix + hi, end: prefix + i, tokens: side.slice(prefix + hj, prefix + j) })
  }
  while (i < rows || j < cols) {
    if (i < rows && j < cols && base[prefix + i] === side[prefix + j]) {
      flush()
      i += 1
      j += 1
      ;[hi, hj] = [i, j]
    } else if (j >= cols || (i < rows && lcs[(i + 1) * width + j]! >= lcs[i * width + j + 1]!)) i += 1
    else j += 1
  }
  flush()
  return out
}
