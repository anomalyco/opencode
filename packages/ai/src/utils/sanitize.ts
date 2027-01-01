import { Duration, Schema } from "effect"
import { Media } from "../media.js"
import { Secret } from "../secret.js"
import { isRecord } from "./record.js"

/**
 * Make one string safe to send: repair lone UTF-16 surrogates and drop NUL bytes. A NUL is
 * well-formed UTF-16, so providers reject it separately (`String must not contain null bytes`);
 * it arrives from shell output and stays in history, where every later request replays it.
 * Strings that need neither are returned by reference.
 */
const repair = (value: string) => {
  const wellFormed = value.isWellFormed() ? value : value.toWellFormed()
  return wellFormed.includes("\u0000") ? wellFormed.replaceAll("\u0000", "") : wellFormed
}

/**
 * Replace lone UTF-16 surrogates and drop NUL bytes in every string, key and nested value.
 * Unchanged subtrees are returned by reference so requests with large histories are not copied.
 */
export const sanitizeSurrogates = <T>(value: T): T => {
  // A generic `T` doesn't narrow on `typeof`, so each branch returns the kind it was given as `T`.
  if (typeof value === "string") return repair(value) as T
  if (Array.isArray(value)) {
    if (Object.getPrototypeOf(value) !== Array.prototype) return value.map(sanitizeSurrogates) as T
    let items: unknown[] | undefined
    for (let index = 0; index < value.length; index++) {
      const current = value[index]
      const next = sanitizeSurrogates(current)
      if (next !== current) {
        items ??= value.slice()
        items[index] = next
      }
    }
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
  let entries: Array<[string, unknown]> | undefined
  for (const key in value) {
    if (!Object.hasOwn(value, key)) continue
    const entry = value[key]
    const nextKey = repair(key)
    const nextEntry = sanitizeSurrogates(entry)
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
  // Changed nodes and other objects (such as Date) are copied into plain records as before. Unchanged plain
  // records and Schema class instances are kept: a copy would hold the same fields, and Schema constructors
  // decode such a copy back into an equal instance.
  if (entries !== undefined) return Object.fromEntries(entries) as T
  if (Object.getPrototypeOf(value) === Object.prototype || Schema.isSchema(value.constructor)) return value
  return Object.fromEntries(Object.entries(value)) as T
}
