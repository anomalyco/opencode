import { Duration, Schema } from "effect"
import { Media } from "../media.js"
import { Secret } from "../secret.js"
import { isRecord } from "./record.js"

/**
 * Replace lone UTF-16 surrogates and strip NUL bytes in every string, key and nested value. Unchanged
 * subtrees are returned by reference so requests with large histories are not copied.
 */
export const sanitizeSurrogates = <T>(value: T): T => {
  // A generic `T` doesn't narrow on `typeof`, so each branch returns the kind it was given as `T`.
  if (typeof value === "string") {
    const wellFormed = value.isWellFormed() ? value : value.toWellFormed()
    return (wellFormed.includes("\u0000") ? wellFormed.replaceAll("\u0000", "") : wellFormed) as T
  }
  if (Array.isArray(value)) {
    const items = value.map(sanitizeSurrogates)
    return (
      Object.getPrototypeOf(value) === Array.prototype && items.every((item, index) => item === value[index])
        ? value
        : items
    ) as T
  }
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
  if (!isRecord(value)) return value
  const entries = Object.entries(value)
  const sanitized = entries.map(([key, entry]) => [sanitizeSurrogates(key), sanitizeSurrogates(entry)] as const)
  // Changed nodes and other objects (such as Date) are copied into plain records as before. Unchanged plain
  // records and Schema class instances are kept: a copy would hold the same fields, and Schema constructors
  // decode such a copy back into an equal instance.
  if (
    sanitized.every(([key, entry], index) => key === entries[index][0] && entry === entries[index][1]) &&
    (Object.getPrototypeOf(value) === Object.prototype || Schema.isSchema(value.constructor))
  )
    return value
  return Object.fromEntries(sanitized) as T
}
