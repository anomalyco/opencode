import { Schema } from "effect"
import { Media } from "../media.js"
import { isRecord } from "./record.js"

/**
 * Replace lone UTF-16 surrogates and remove NUL bytes in every string, key and nested value.
 * A NUL is well-formed UTF-16, so `isWellFormed` keeps it, and some providers reject the
 * request with "String must not contain null bytes". Tool output can contain one
 * legitimately, and the next turn replays it from history. Unchanged subtrees are
 * returned by reference so requests with large histories are not copied.
 */
export const sanitizeSurrogates = <T>(value: T): T => {
  if (typeof value === "string") {
    const wellFormed = value.isWellFormed() ? value : value.toWellFormed()
    if (!wellFormed.includes("\0")) return wellFormed as T
    return wellFormed.replaceAll("\0", "") as T
  }
  if (Array.isArray(value)) {
    const items = value.map(sanitizeSurrogates)
    return (
      Object.getPrototypeOf(value) === Array.prototype && items.every((item, index) => item === value[index])
        ? value
        : items
    ) as T
  }
  // Media assets carry binary or base64 payloads and a lazy byte cache; flattening them into a record would drop both.
  if (value instanceof Uint8Array || value instanceof Error || value instanceof Media.Asset) return value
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
