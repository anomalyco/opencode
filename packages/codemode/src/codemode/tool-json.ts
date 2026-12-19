import type { Schema } from "effect"

// Use Bun's intrinsic boxed-value checks without making browser bundles resolve Node builtins.
const types = typeof Bun === "undefined" ? undefined : process.getBuiltinModule("util/types")
const json: JSON & { isRawJSON?: (value: unknown) => value is { rawJSON: string } } = JSON

type Frame = { parent: Frame | undefined; index: number } & (
  | { source: unknown[]; target: Schema.Json[]; keys: undefined }
  | { source: Record<string, unknown>; target: Record<string, Schema.Json>; keys: string[] }
)

/** @internal Copy a tool value as JSON, preserving the host runtime's serialization semantics. */
export function jsonValue(input: unknown): Schema.Json | undefined {
  // Other engines have different nesting limits and errors. Native conversion is also faster
  // for binary results, which serialize as many small numbers rather than large strings.
  if (!types || ArrayBuffer.isView(input)) {
    const text = JSON.stringify(input)
    return text === undefined ? undefined : JSON.parse(text)
  }
  if (input === null || typeof input === "string" || typeof input === "boolean") return input

  // Walk depth-first without relying on the much smaller JS call stack. Only ancestors are cycles:
  // a shared value in two sibling properties must be read and copied twice.
  let top: Frame | undefined
  let depth = 0
  let ancestors: Set<object> | undefined

  function copy(value: unknown, key: string): Schema.Json | undefined {
    // Call toJSON once per property, even on functions, but not again on its return value.
    if (value !== null && (typeof value === "object" || typeof value === "function" || typeof value === "bigint")) {
      const method = (value as { toJSON?: unknown }).toJSON
      // oxlint-disable-next-line no-restricted-globals -- A tool's toJSON can shadow Function.prototype.call.
      if (typeof method === "function") value = Reflect.apply(method, value, [key])
    }
    if (typeof value === "object" && value !== null && types?.isBoxedPrimitive(value)) {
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
    // A shallow result needs no Set. Index deeper chains to keep the walk linear.
    if (!ancestors && depth === 8) {
      ancestors = new Set()
      for (let parent = top; parent; parent = parent.parent) ancestors.add(parent.source)
    }
    if (ancestors ? ancestors.has(value) : contains(top, value))
      throw new TypeError("JSON.stringify cannot serialize cyclic structures.")
    ancestors?.add(value)
    // Match Bun's JSON nesting limit, including getters that keep producing fresh objects.
    if (depth++ >= 40_000) throw new RangeError("Maximum call stack size exceeded.")
    if (Array.isArray(value)) {
      const target = new Array<Schema.Json>(Math.max(0, Math.trunc(value.length) || 0))
      top = { parent: top, source: value, target, index: 0, keys: undefined }
      return target
    }

    const target: Record<string, Schema.Json> = {}
    top = { parent: top, source: value as Record<string, unknown>, target, index: 0, keys: Object.keys(value) }
    return target
  }

  const result = copy(input, "")
  while (top) {
    const frame: Frame = top
    const i = frame.index++
    if (i === (frame.keys ?? frame.target).length) {
      ancestors?.delete(frame.source)
      depth--
      top = frame.parent
      continue
    }
    if (frame.keys === undefined) {
      const value = copy(frame.source[i], String(i)) ?? null
      if (i in frame.target) {
        define(frame.target, i, value)
        continue
      }
      frame.target[i] = value
      continue
    }
    const key = frame.keys[i]
    const item = copy(frame.source[key], key)
    if (item === undefined) continue
    if (key in frame.target) {
      define(frame.target, key, item)
      continue
    }
    frame.target[key] = item
  }
  return result
}

function contains(frame: Frame | undefined, value: object) {
  for (let parent = frame; parent; parent = parent.parent) {
    if (parent.source === value) return true
  }
  return false
}

// JSON.parse creates own data properties even for "__proto__" and inherited array accessors.
function define(target: object, key: string | number, value: Schema.Json) {
  Object.defineProperty(target, key, { value, enumerable: true, writable: true, configurable: true })
}
