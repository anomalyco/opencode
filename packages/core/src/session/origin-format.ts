export * as OriginFormat from "./origin-format.js"

/** Prefix initial subagent spawns already carry, so they are not framed a second time. */
export const SUBAGENT_SPAWN_PREFIX = "You are a subagent spawned by another session."

/** Prefix Code Mode subagent spawns already carry, so they are not framed a second time. */
export const CODEMODE_SUBAGENT_SPAWN_PREFIX = "You are a subagent started by a Code Mode script."

const MAX_INLINE_CHARS = 200

/**
 * Sanitizes an origin field interpolated into a single-line `[…]` tag: collapses control and line-separator
 * characters to spaces, strips square brackets, trims, and caps length so untrusted labels cannot break out of tags.
 */
export const sanitizeInline = (value: string) => {
  const cleaned = value
    .replace(/[\u0000-\u001f\u007f-\u009f\u2028\u2029\u202a-\u202e\u2066-\u2069]+/g, " ")
    .replaceAll("[", "")
    .replaceAll("]", "")
    .trim()
  if (cleaned.length <= MAX_INLINE_CHARS) return cleaned
  // Count code points so a surrogate pair is never split.
  return Array.from(cleaned).slice(0, MAX_INLINE_CHARS).join("").trimEnd()
}
