import { Duration, Schema } from "effect"
import { Media } from "../media.js"
import { Secret } from "../secret.js"

// Each code unit must be non-NUL and either outside the surrogate range or part of a pair.
const clean = /^[^\0\uD800-\uDFFF]*(?:[\uD800-\uDBFF][\uDC00-\uDFFF][^\0\uD800-\uDFFF]*)*$/

function text(s: string) {
  return clean.test(s) ? s : s.toWellFormed().replaceAll("\0", "")
}

/** Repair lone surrogates and remove NULs from request strings and keys. Reuse unchanged subtrees. */
export const sanitizeSurrogates = <T>(value: T): T => {
  if (typeof value === "string") return text(value) as T
  if (typeof value !== "object" || value === null) return value
  if (Array.isArray(value)) {
    if (Object.getPrototypeOf(value) !== Array.prototype) return value.map(sanitizeSurrogates) as T
    let copy: unknown[] | undefined
    for (let i = 0; i < value.length; i++) {
      const original = value[i]
      const item = sanitizeSurrogates(original)
      if (item === original) continue
      copy ??= value.slice()
      copy[i] = item
    }
    return (copy ?? value) as T
  }
  // Media and byte arrays carry binary data. Errors, secrets and durations rely on their prototypes.
  const plain = Object.getPrototypeOf(value) === Object.prototype
  if (
    !plain &&
    (value instanceof Uint8Array ||
      value instanceof Error ||
      value instanceof Media.Asset ||
      value instanceof Secret ||
      Duration.isDuration(value))
  )
    return value
  // Copy only changed records and non-schema objects. Keep entry order if sanitized keys collide.
  const keys = Object.keys(value)
  const record = value as Record<string, unknown>
  let entries: [string, unknown][] | undefined = plain || Schema.isSchema(value.constructor) ? undefined : []
  for (let i = 0; i < keys.length; i++) {
    const key = keys[i]
    const name = text(key)
    const original = record[key]
    const item = sanitizeSurrogates(original)
    if (!entries && name === key && item === original) continue
    entries ??= keys.slice(0, i).map((k) => [k, record[k]])
    entries.push([name, item])
  }
  return entries ? (Object.fromEntries(entries) as T) : value
}
