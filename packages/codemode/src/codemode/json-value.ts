import type { Json } from "psychoscript/effect"

/**
 * A few large strings (e.g. a tool returning file contents) are expensive to copy through a JSON document.
 * Copy plain containers directly, leaving accessors, toJSON, sparse arrays, deep nesting and huge object graphs
 * to the native serializer. Inspect descriptors so fallback doesn't read getters twice.
 */
export function toJsonValue(value: unknown): Json | undefined {
  // Walking a plain node is cheap next to encoding its text, so the node budget only stops pathological graphs.
  // The depth limit bounds recursion and catches cycles, which the native fallback then rejects.
  let budget = 100_000
  function copy(input: unknown, depth: number): Json | undefined {
    if (input === null || typeof input === "string" || typeof input === "boolean") return input
    if (typeof input === "number") return Number.isFinite(input) ? input || 0 : null
    if (typeof input !== "object" || depth > 64 || --budget < 0 || "toJSON" in input) return undefined
    if (Array.isArray(input)) {
      if (input.length > budget) return undefined
      const result: Json[] = []
      for (let i = 0; i < input.length; i++) {
        const item = copy(Object.getOwnPropertyDescriptor(input, i)?.value, depth + 1)
        if (item === undefined) return undefined
        result.push(item)
      }
      return result
    }
    const prototype = Object.getPrototypeOf(input)
    if (prototype !== Object.prototype && prototype !== null) return undefined
    const result: Record<string, Json> = {}
    for (const key of Object.keys(input)) {
      if (key === "__proto__" || --budget < 0) return undefined
      const item = copy(Object.getOwnPropertyDescriptor(input, key)?.value, depth + 1)
      if (item === undefined) return undefined
      result[key] = item
    }
    return result
  }

  const result = copy(value, 0)
  if (result !== undefined) return result
  const text = JSON.stringify(value)
  return text === undefined ? undefined : JSON.parse(text)
}
