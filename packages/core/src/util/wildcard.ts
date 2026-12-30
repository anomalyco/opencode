export * as Wildcard from "./wildcard.js"

// Bounds the memory compiled patterns retain. Weight is the pattern length plus 64 per compiled segment.
const CACHE_BUDGET = 500_000
const CACHE_MAX_WEIGHT = 4096
// Commands run to tens of kilobytes; refolding one per rule costs more than the old RegExp.
const MEMO_MAX_LENGTH = 1_000_000
// Longest needle handed to `indexOf`, which can be quadratic on crafted input.
const PROBE_LENGTH = 48
const NON_ASCII = /[^\x00-\x7f]/

type Compiled = ReturnType<typeof compile>
// Per case mode. A ruleset tests one resource and its alias against every rule, so keep the last two prepared inputs.
const modes = [0, 1].map(() => ({
  cache: new Map<string, Compiled>(),
  weight: 0,
  recent: [
    { input: "", text: "" },
    { input: "", text: "" },
  ],
}))
const foldable = new Map<number, boolean>()

/** Windows matches without case by default; `ignoreCase` overrides that per call (e.g. macOS file rules, or Linux sandboxes on Windows). */
export function match(input: string, pattern: string, ignoreCase = process.platform === "win32") {
  if (pattern === "*") return true
  const mode = modes[ignoreCase ? 1 : 0]
  let compiled = mode.cache.get(pattern)
  if (!compiled) {
    compiled = compile(normalize(pattern, ignoreCase))
    const weight = pattern.length + 64 * (compiled.inner.length + 1)
    if (weight <= CACHE_MAX_WEIGHT) {
      if (mode.weight + weight > CACHE_BUDGET) {
        mode.cache.clear()
        mode.weight = 0
      }
      mode.cache.set(pattern, compiled)
      mode.weight += weight
    }
  }
  if (input.length < compiled.min) return false
  if (input.length > MEMO_MAX_LENGTH) return test(compiled, normalize(input, ignoreCase))

  const memo = mode.recent
  if (memo[0].input !== input) {
    const previous = memo[0]
    memo[0] = memo[1].input === input ? memo[1] : { input, text: normalize(input, ignoreCase) }
    memo[1] = previous
  }
  return test(compiled, memo[0].text)
}

function test(compiled: Compiled, text: string) {
  if (!compiled.simple) return matchSegments(compiled, text)
  if (!compiled.single) return compiled.tail === "" ? text.startsWith(compiled.head) : text.endsWith(compiled.tail)
  if (!compiled.open || text.length === compiled.min) return text === compiled.head
  return text.charCodeAt(compiled.min) === 32 && text.startsWith(compiled.head)
}
/** The form `match` compares, so two strings without wildcards match exactly when their normalized forms are equal. */
export function normalize(value: string, ignoreCase = process.platform === "win32") {
  const text = value.includes("\\") ? value.replaceAll("\\", "/") : value
  return ignoreCase ? fold(text) : text
}

// Same canonical form as a non-unicode `/i` RegExp, which folds each UTF-16 code unit on its own. Whole-string
// `toUpperCase` agrees except for surrogate pairs and units that expand or map non-ASCII to ASCII, so keep those.
function fold(value: string) {
  if (!NON_ASCII.test(value)) return value.toUpperCase()
  let text = ""
  let from = 0
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i)
    if (code < 128) continue
    let folds = foldable.get(code)
    if (folds === undefined) {
      const upper = value[i].toUpperCase()
      folds = (code < 0xd800 || code > 0xdfff) && upper.length === 1 && upper.charCodeAt(0) >= 128
      foldable.set(code, folds)
    }
    if (folds) continue
    text += value.slice(from, i).toUpperCase() + value[i]
    from = i + 1
  }
  return text + value.slice(from).toUpperCase()
}

function compile(pattern: string) {
  // A trailing " *" also matches the bare prefix; " **" does not.
  const open = pattern.endsWith(" *")
  const segments = (open ? pattern.slice(0, -2) : pattern).split(/\*+/)
  const head = segments[0]
  const tail = segments[segments.length - 1]
  const single = segments.length === 1
  return {
    head,
    tail,
    open,
    single,
    min: segments.reduce((total, segment) => total + segment.length, 0),
    simple: !pattern.includes("?") && (single || (!open && segments.length === 2 && (head === "" || tail === ""))),
    inner: segments.slice(1, -1).map(searcher),
    spaced: open && !single && tail !== "" ? searcher(tail + " ") : undefined,
  }
}

function matchSegments(compiled: Compiled, text: string) {
  if (!matchesAt(text, compiled.head, 0)) return false
  if (compiled.single) return text.length === compiled.min || (compiled.open && text.charCodeAt(compiled.min) === 32)
  const end = compiled.open ? text.length : text.length - compiled.tail.length
  if (!compiled.open && !matchesAt(text, compiled.tail, end)) return false
  let from = compiled.head.length
  for (const search of compiled.inner) {
    from = search(text, from, end)
    if (from < 0) return false
  }
  if (!compiled.spaced) return true
  const last = text.length - compiled.tail.length
  return (last >= from && matchesAt(text, compiled.tail, last)) || compiled.spaced(text, from, end) >= 0
}

function matchesAt(text: string, segment: string, index: number) {
  if (text.startsWith(segment, index)) return true
  if (!segment.includes("?")) return false
  for (let i = 0; i < segment.length; i++) {
    const code = segment.charCodeAt(i)
    if (code !== 63 && code !== text.charCodeAt(index + i)) return false
  }
  return true
}

/** Finds the leftmost `segment` within `text[from, end)` and returns where it ends, or -1. */
function searcher(segment: string) {
  const length = segment.length
  if (length <= PROBE_LENGTH && !segment.includes("?"))
    return (text: string, from: number, end: number) => {
      const index = text.indexOf(segment, from)
      return index < 0 || index + length > end ? -1 : index + length
    }
  const anchor = segment.split("?").reduce((longest, run) => (run.length > longest.length ? run : longest))
  const offset = segment.indexOf(anchor)
  const probe = anchor.slice(0, PROBE_LENGTH)
  const fallback = anchor === segment ? kmp : shiftAnd
  return (text: string, from: number, end: number) => {
    let budget = 4 * (end - from) + 1024
    for (let start = from; ; start++) {
      const found = text.indexOf(probe, start + offset)
      start = found - offset
      if (found < 0 || start + length > end) return -1
      if (matchesAt(text, segment, start)) return start + length
      budget -= length
      if (budget < 0) return fallback(text, segment, start + 1, end)
    }
  }
}

// Knuth-Morris-Pratt search for literals, O(n + m) once repeated near misses exhaust the budget.
function kmp(text: string, segment: string, from: number, end: number) {
  const border = new Int32Array(segment.length)
  for (let i = 1, k = 0; i < segment.length; i++) {
    while (k > 0 && segment.charCodeAt(k) !== segment.charCodeAt(i)) k = border[k - 1]
    if (segment.charCodeAt(k) === segment.charCodeAt(i)) k++
    border[i] = k
  }
  for (let i = from, k = 0; i < end; i++) {
    const code = text.charCodeAt(i)
    while (k > 0 && segment.charCodeAt(k) !== code) k = border[k - 1]
    if (segment.charCodeAt(k) === code && ++k === segment.length) return i + 1
  }
  return -1
}

// Bit-parallel search where `?` matches any unit, O(n * m / 32).
function shiftAnd(text: string, segment: string, from: number, end: number) {
  const words = Math.ceil(segment.length / 32)
  const any = new Int32Array(words)
  const masks = new Map<number, Int32Array>()
  for (let i = 0; i < segment.length; i++) {
    const code = segment.charCodeAt(i)
    if (code !== 63 && !masks.has(code)) masks.set(code, new Int32Array(words))
    const mask = masks.get(code) ?? any
    mask[i >>> 5] |= 1 << (i & 31)
  }
  const state = new Int32Array(words)
  const last = segment.length - 1
  for (let i = from; i < end; i++) {
    const mask = masks.get(text.charCodeAt(i)) ?? any
    let carry = 1
    for (let word = 0; word < words; word++) {
      const previous = state[word]
      state[word] = ((previous << 1) | carry) & (mask[word] | any[word])
      carry = previous >>> 31
    }
    if (state[last >>> 5] & (1 << (last & 31))) return i + 1
  }
  return -1
}
