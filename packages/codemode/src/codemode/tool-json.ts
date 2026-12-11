import { types } from "node:util"
import type { Schema } from "effect"

const json: JSON & { isRawJSON?: (value: unknown) => value is { rawJSON: string } } = JSON

type Frame =
  | { source: unknown[]; target: Schema.Json[]; index: number; keys: undefined }
  | { source: Record<string, unknown>; target: Record<string, Schema.Json>; index: number; keys: string[] }

/** @internal Copy a tool value as JSON without allocating and parsing the serialized text. */
export function jsonValue(input: unknown): Schema.Json | undefined {
  // Walk depth-first without relying on the much smaller JS call stack. Only ancestors are cycles:
  // a shared value in two sibling properties must be read and copied twice.
  const stack: Frame[] = []
  const ancestors = new Set<object>()

  function copy(value: unknown, key: string): Schema.Json | undefined {
    // Call toJSON once per property, even on functions, but not again on its return value.
    if (value !== null && (typeof value === "object" || typeof value === "function" || typeof value === "bigint")) {
      const method = (value as { toJSON?: unknown }).toJSON
      // oxlint-disable-next-line no-restricted-globals -- A tool's toJSON can shadow Function.prototype.call.
      if (typeof method === "function") value = Reflect.apply(method, value, [key])
    }
    if (typeof value === "object" && value !== null && types.isBoxedPrimitive(value)) {
      if (types.isStringObject(value)) return String(value)
      if (types.isBooleanObject(value)) return Boolean.prototype.valueOf.call(value)
      if (types.isNumberObject(value)) value = +value
      if (types.isBigIntObject(value)) value = BigInt.prototype.valueOf.call(value)
    }

    if (value === null || typeof value === "string" || typeof value === "boolean") return value
    if (typeof value === "number") return Number.isFinite(value) ? value || 0 : null
    if (typeof value === "bigint") throw new TypeError("JSON.stringify cannot serialize BigInt.")
    if (typeof value !== "object") return undefined
    if (json.isRawJSON?.(value)) return JSON.parse(value.rawJSON)
    if (ancestors.has(value)) throw new TypeError("JSON.stringify cannot serialize cyclic structures.")
    // Match Bun's JSON nesting limit, including getters that keep producing fresh objects.
    if (stack.length >= 40_000) throw new RangeError("Maximum call stack size exceeded.")
    ancestors.add(value)
    if (Array.isArray(value)) {
      const target = new Array<Schema.Json>(Math.max(0, Math.trunc(value.length) || 0))
      stack.push({ source: value, target, index: 0, keys: undefined })
      return target
    }

    const target: Record<string, Schema.Json> = {}
    stack.push({ source: value as Record<string, unknown>, target, index: 0, keys: Object.keys(value) })
    return target
  }

  const result = copy(input, "")
  while (stack.length) {
    const frame = stack[stack.length - 1]
    const i = frame.index++
    if (i === (frame.keys ?? frame.target).length) {
      ancestors.delete(frame.source)
      stack.pop()
      continue
    }
    if (frame.keys === undefined) {
      frame.target[i] = copy(frame.source[i], String(i)) ?? null
      continue
    }
    const key = frame.keys[i]
    const item = copy(frame.source[key], key)
    if (item === undefined) continue
    // JSON.parse creates own data properties, including for "__proto__".
    if (key in frame.target) {
      Object.defineProperty(frame.target, key, { value: item, enumerable: true, writable: true, configurable: true })
      continue
    }
    frame.target[key] = item
  }
  return result
}
