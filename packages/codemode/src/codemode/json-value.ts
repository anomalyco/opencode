import type { Json } from "psychoscript/effect"

/**
 * The value `JSON.parse(JSON.stringify(value))` gives, built directly: strings are reused rather than encoded into
 * and decoded from a temporary JSON document, so a large tool result does not block the event loop being copied twice.
 * Follows `JSON.stringify`: `toJSON`, boxed primitives, non-finite numbers and `-0`, dropped `undefined`, functions
 * and symbols (null in arrays), and a TypeError for cycles and BigInt.
 */
export const toJsonValue = (value: unknown): Json | undefined => {
  const seen = new Set<object>()
  const visit = (key: string, input: unknown): Json | undefined => {
    let value = input
    if (
      value !== null &&
      (typeof value === "object" || typeof value === "bigint") &&
      typeof (value as { toJSON?: unknown }).toJSON === "function"
    )
      value = (value as { toJSON: (key: string) => unknown }).toJSON(key)
    if (value instanceof Number) value = Number(value)
    else if (value instanceof String) value = String(value)
    else if (value instanceof Boolean) value = value.valueOf()
    else if (value instanceof BigInt) value = value.valueOf()
    if (value === null || typeof value === "boolean" || typeof value === "string") return value
    if (typeof value === "number") return Number.isFinite(value) ? (value === 0 ? 0 : value) : null
    if (typeof value === "bigint") throw new TypeError("Do not know how to serialize a BigInt")
    if (typeof value !== "object") return undefined
    if (seen.has(value)) throw new TypeError("JSON.stringify cannot serialize cyclic structures.")
    seen.add(value)
    try {
      if (Array.isArray(value)) {
        const length = value.length
        const result: Json[] = new Array(length)
        for (let index = 0; index < length; index++) result[index] = visit(String(index), value[index]) ?? null
        return result
      }
      const record = value as Record<string, unknown>
      const result: { [key: string]: Json } = {}
      for (const name of Object.keys(record)) {
        const item = visit(name, record[name])
        if (item === undefined) continue
        if (name === "__proto__")
          Object.defineProperty(result, name, { value: item, enumerable: true, writable: true, configurable: true })
        else result[name] = item
      }
      return result
    } finally {
      seen.delete(value)
    }
  }
  return visit("", value)
}
