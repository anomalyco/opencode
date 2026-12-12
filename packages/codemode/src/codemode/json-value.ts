import type { Json } from "psychoscript/effect"

/**
 * A few large strings (e.g. a tool returning file contents) are expensive to copy through a JSON document.
 * Copy small plain containers directly, leaving accessors, toJSON, sparse arrays and large object graphs to
 * the native serializer. Inspect descriptors so fallback doesn't read getters twice.
 */
export function toJsonValue(value: unknown): Json | undefined {
  // Bound both traversal overhead and recursion, including cycles.
  let budget = 256
  function copy(input: unknown): Json | undefined {
    if (input === null || typeof input === "string" || typeof input === "boolean") return input
    if (typeof input === "number") return Number.isFinite(input) ? input || 0 : null
    if (typeof input !== "object" || --budget < 0 || "toJSON" in input) return undefined
    if (Array.isArray(input)) {
      if (input.length > budget) return undefined
      const result: Json[] = []
      for (let i = 0; i < input.length; i++) {
        const item = copy(Object.getOwnPropertyDescriptor(input, i)?.value)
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
      const item = copy(Object.getOwnPropertyDescriptor(input, key)?.value)
      if (item === undefined) return undefined
      result[key] = item
    }
    return result
  }

  const result = copy(value)
  if (result !== undefined) return result
  const text = JSON.stringify(value)
  return text === undefined ? undefined : JSON.parse(text)
}
