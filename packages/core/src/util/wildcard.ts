export * as Wildcard from "./wildcard.js"

/** Windows matches without case by default; `ignoreCase` overrides that per call (e.g. macOS file rules, or Linux sandboxes on Windows). */
export function match(input: string, pattern: string, ignoreCase = process.platform === "win32") {
  const normalized = input.replaceAll("\\", "/")
  const glob = pattern.replaceAll("\\", "/")
  // A trailing " *" also matches the bare prefix, so `ls *` matches `ls`.
  if (glob.endsWith(" *") && scan(normalized, glob.slice(0, -2), ignoreCase)) return true
  return scan(normalized, glob, ignoreCase)
}

// Linear-time glob scan: a regex with many `.*` backtracks exponentially in V8 when the match fails.
function scan(input: string, pattern: string, ignoreCase: boolean) {
  let i = 0
  let p = 0
  let star = -1
  let resume = 0
  while (i < input.length) {
    if (pattern[p] === "*") {
      star = p++
      resume = i
      continue
    }
    if (p < pattern.length && (pattern[p] === "?" || same(pattern[p], input[i], ignoreCase))) {
      i++
      p++
      continue
    }
    if (star === -1) return false
    p = star + 1
    i = ++resume
  }
  while (pattern[p] === "*") p++
  return p === pattern.length
}

function same(a: string, b: string, ignoreCase: boolean) {
  return a === b || (ignoreCase && fold(a) === fold(b))
}

// Same per-code-unit case folding as a non-unicode `i` RegExp.
function fold(char: string) {
  const upper = char.toUpperCase()
  return upper.length === 1 && !(char.charCodeAt(0) >= 128 && upper.charCodeAt(0) < 128) ? upper : char
}
