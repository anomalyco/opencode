export * as OriginFormat from "./origin-format.js"

/** Prefix initial subagent spawns already carry, so they are not framed a second time. */
export const SUBAGENT_SPAWN_PREFIX = "You are a subagent spawned by another session."

const MAX_INLINE_CHARS = 200

/**
 * Sanitizes an origin field interpolated into a single-line `[…]` tag: collapses control and line-separator
 * characters to spaces, strips square brackets, trims, and caps length so untrusted labels cannot break out of tags.
 */
export const sanitizeInline = (value: string) => {
  const cleaned = value
    .replace(/[\u0000-\u001f\u007f\u2028\u2029]+/g, " ")
    .replaceAll("[", "")
    .replaceAll("]", "")
    .trim()
  if (cleaned.length <= MAX_INLINE_CHARS) return cleaned
  // Count code points so a surrogate pair is never split.
  let end = 0
  let kept = 0
  for (const char of cleaned) {
    if (kept === MAX_INLINE_CHARS) break
    end += char.length
    kept++
  }
  return cleaned.slice(0, end).trimEnd()
}
