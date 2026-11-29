export * as Wildcard from "./wildcard.js"

const MAX_CACHE = 8192
const cacheS = new Map<string, Compiled>()
const cacheSI = new Map<string, Compiled>()
const evictOrder = new Map<string, { flags: "s" | "si"; pattern: string }>()

type Compiled =
  | { readonly kind: "literal"; readonly value: string }
  | { readonly kind: "regex"; readonly value: RegExp }

/** Windows always matches without case; `ignoreCase` extends that to other callers, such as file rules on macOS. */
export function match(input: string, pattern: string, ignoreCase = false) {
  const flags = process.platform === "win32" || ignoreCase ? "si" : "s"
  const compiled = lookup(pattern, flags)
  const normalized = input.replaceAll("\\", "/")
  return compiled.kind === "literal" ? compiled.value === normalized : compiled.value.test(normalized)
}

// Permission and Tool.snapshot scan the same config patterns on every step.
// Each flags table is keyed by the original pattern so a hit does not build flags + "\0" + pattern.
// Case-sensitive patterns without * or ? compare slash-normalized literals; ignoreCase and globs still use regex.
// One FIFO bounds both tables. The cap is large enough to hold a full ruleset so an ordered
// scan of many distinct patterns does not thrash.
function lookup(pattern: string, flags: "s" | "si") {
  const table = flags === "si" ? cacheSI : cacheS
  const hit = table.get(pattern)
  if (hit) return hit
  const compiled = compile(pattern, flags)
  if (evictOrder.size >= MAX_CACHE) {
    const oldest = evictOrder.entries().next().value
    if (oldest !== undefined) {
      evictOrder.delete(oldest[0])
      const evicted = oldest[1]
      const evictedTable = evicted.flags === "si" ? cacheSI : cacheS
      evictedTable.delete(evicted.pattern)
    }
  }
  table.set(pattern, compiled)
  evictOrder.set(flags + "\0" + pattern, { flags, pattern })
  return compiled
}

function compile(pattern: string, flags: "s" | "si"): Compiled {
  const normalized = pattern.replaceAll("\\", "/")
  if (flags === "s" && !normalized.includes("*") && !normalized.includes("?")) {
    return { kind: "literal", value: normalized }
  }
  let escaped = normalized
    .replace(/[.+^${}()|[\]\\]/g, "\\$&")
    .replace(/\*/g, ".*")
    .replace(/\?/g, ".")
  if (escaped.endsWith(" .*")) escaped = escaped.slice(0, -3) + "( .*)?"
  return { kind: "regex", value: new RegExp("^" + escaped + "$", flags) }
}
