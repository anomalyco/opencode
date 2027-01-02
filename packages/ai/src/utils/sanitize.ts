import { Duration, Schema } from "effect"
import { Media } from "../media.js"
import { Secret } from "../secret.js"
import { isRecord } from "./record.js"

/**
 * Replace lone UTF-16 surrogates in every string, key and nested value. Unchanged
 * subtrees are returned by reference so requests with large histories are not copied.
 */
export const sanitizeSurrogates = <T>(value: T): T => sanitize(value, new WeakSet())

const sanitize = <T>(value: T, seen: WeakSet<object>): T => {
  // A generic `T` doesn't narrow on `typeof`, so each branch returns the kind it was given as `T`.
  if (typeof value === "string") return (value.isWellFormed() ? value : value.toWellFormed()) as T
  if (Array.isArray(value)) {
    if (seen.has(value)) return value
    seen.add(value)
    if (Object.getPrototypeOf(value) !== Array.prototype) {
      const mapped = value.map((item) => sanitize(item, seen)) as T
      seen.delete(value)
      return mapped
    }
    let items: unknown[] | undefined
    for (let index = 0; index < value.length; index++) {
      const current = value[index]
      const next = sanitize(current, seen)
      if (next !== current) {
        items ??= value.slice()
        items[index] = next
      }
    }
    seen.delete(value)
    return (items ?? value) as T
  }
  if (!isRecord(value)) return value
  // Media assets carry binary or base64 payloads and a lazy byte cache, a secret hides its value, and a `Duration` (an
  // `http.timeout`) is known by its prototype; flattening any of them into a record would drop that.
  if (
    value instanceof Uint8Array ||
    value instanceof Error ||
    value instanceof Media.Asset ||
    value instanceof Secret ||
    Duration.isDuration(value)
  )
    return value
  if (seen.has(value)) return value
  seen.add(value)
  let entries: Array<[string, unknown]> | undefined
  for (const key in value) {
    if (!Object.hasOwn(value, key)) continue
    const entry = value[key]
    const nextKey = key.isWellFormed() ? key : key.toWellFormed()
    const nextEntry = sanitize(entry, seen)
    if (entries !== undefined) {
      entries.push([nextKey, nextEntry])
      continue
    }
    if (nextKey !== key || nextEntry !== entry) {
      entries = []
      for (const prev in value) {
        if (!Object.hasOwn(value, prev)) continue
        if (prev === key) break
        entries.push([prev, value[prev]])
      }
      entries.push([nextKey, nextEntry])
    }
  }
  seen.delete(value)
  // Changed nodes and other objects (such as Date) are copied into plain records as before. Unchanged plain
  // records and Schema class instances are kept: a copy would hold the same fields, and Schema constructors
  // decode such a copy back into an equal instance.
  if (entries !== undefined) return Object.fromEntries(entries) as T
  if (Object.getPrototypeOf(value) === Object.prototype || Schema.isSchema(value.constructor)) return value
  return Object.fromEntries(Object.entries(value)) as T
}
