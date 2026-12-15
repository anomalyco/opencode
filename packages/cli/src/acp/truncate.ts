// ACP stdio transports have a practical per-message ceiling. A single
// session update carrying a very large text field (a big `read` output, a long
// shell log) can exceed it and kill the client's stdio channel for the whole
// session (https://github.com/sst/opencode/issues/17019 observed ~64KB).
//
// Every session update funnels through ACPConnection.sessionUpdate, so the guard
// lives there: an update that already fits passes through untouched; one that
// doesn't gets its largest strings truncated first, and only as much as needed
// to fit, with each cut marked so the client can tell it happened.

const MAX_MESSAGE_BYTES = 56 * 1024 // under the ~64KB boundary, with room for JSON-RPC framing
const MIN_FIELD_BYTES = 512 // below this a field is not worth cutting
const MARKER = "…[truncated]"

interface Field {
  readonly holder: Record<string, unknown> | unknown[]
  readonly key: string | number
  text: string
}

function byteLength(value: string) {
  return Buffer.byteLength(value, "utf8")
}

function serializedSize(value: unknown): number {
  try {
    return byteLength(JSON.stringify(value) ?? "")
  } catch {
    return Number.MAX_SAFE_INTEGER // not JSON-serializable: treat as oversized, let the truncation walk run
  }
}

function collectFields(value: unknown, fields: Field[]) {
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i++) {
      const item = value[i]
      if (typeof item === "string") {
        if (byteLength(item) >= MIN_FIELD_BYTES) fields.push({ holder: value, key: i, text: item })
      } else collectFields(item, fields)
    }
    return
  }
  if (value && typeof value === "object") {
    for (const [key, item] of Object.entries(value)) {
      if (typeof item === "string") {
        if (byteLength(item) >= MIN_FIELD_BYTES) fields.push({ holder: value as Record<string, unknown>, key, text: item })
      } else collectFields(item, fields)
    }
  }
}

/**
 * Truncate a session update's large text fields until the serialized message
 * fits the stdio budget. Largest fields are cut first; every cut is marked.
 * Returns the input unchanged when it already fits.
 */
export function truncateUpdate<T>(update: T): T {
  if (serializedSize(update) <= MAX_MESSAGE_BYTES) return update
  const clone = structuredClone(update)
  const fields: Field[] = []
  collectFields(clone, fields)
  fields.sort((a, b) => byteLength(b.text) - byteLength(a.text))
  for (const field of fields) {
    if (serializedSize(clone) <= MAX_MESSAGE_BYTES) break
    const over = serializedSize(clone) - MAX_MESSAGE_BYTES
    const keep = Math.max(MIN_FIELD_BYTES, byteLength(field.text) - over - byteLength(MARKER))
    field.holder[field.key] = sliceUtf8(field.text, keep) + MARKER
  }
  return clone
}

function sliceUtf8(text: string, maxBytes: number): string {
  let slice = text.slice(0, maxBytes)
  while (byteLength(slice) > maxBytes) slice = slice.slice(0, -1)
  return slice
}
