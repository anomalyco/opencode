import type { OpenCodeEvent } from "@opencode/protocol/groups/event"

type JsonRecord = Record<string, unknown>

const isRecord = (value: unknown): value is JsonRecord =>
  typeof value === "object" && value !== null && !Array.isArray(value)

const withData = (event: OpenCodeEvent, data: unknown): OpenCodeEvent =>
  ({ ...event, data }) as unknown as OpenCodeEvent

// Envelope and identity keys that must never be truncated or dropped when slimming an oversized event.
const PRESERVED_KEYS = new Set([
  "sessionID",
  "assistantMessageID",
  "parentID",
  "projectID",
  "messageID",
  "inboxID",
  "requestID",
  "callID",
  "shellID",
  "ptyID",
  "jobID",
  "id",
  "type",
  "status",
  "tool",
  "name",
  "executed",
  "ordinal",
  "reason",
  "finish",
  "mime",
  "method",
  "error",
])

const SUMMARY_INPUT_KEYS = new Set(["method", "path", "file", "command", "url", "query", "pattern"])

interface TrimLimits {
  readonly maxString: number
  readonly maxItems: number
  readonly maxKeys: number
  readonly maxDepth: number
}

const TRIM_LEVELS: ReadonlyArray<TrimLimits> = [
  { maxString: 4_096, maxItems: 64, maxKeys: 64, maxDepth: 6 },
  { maxString: 512, maxItems: 16, maxKeys: 32, maxDepth: 4 },
  { maxString: 120, maxItems: 4, maxKeys: 16, maxDepth: 2 },
  { maxString: 32, maxItems: 1, maxKeys: 8, maxDepth: 1 },
]

function truncateString(value: string, limit: number) {
  if (value.length <= limit) return value
  return `${value.slice(0, limit)}… [${value.length - limit} more chars]`
}

function stripInlineMedia(event: OpenCodeEvent): OpenCodeEvent | undefined {
  if (event.type !== "session.tool.success" && event.type !== "session.tool.failed") return
  const data = event.data as JsonRecord
  const content = data.content
  if (!Array.isArray(content)) return
  let changed = false
  const next = content.map((item) => {
    if (!isRecord(item) || item.type !== "file" || typeof item.uri !== "string" || typeof item.mime !== "string")
      return item
    if (!item.uri.startsWith("data:") || item.uri.length <= 1_024) return item
    changed = true
    return { ...item, uri: `data:${item.mime};base64,` }
  })
  if (!changed) return
  return withData(event, { ...data, content: next })
}

function slimProgressMetadata(event: OpenCodeEvent, maxBytes: number): OpenCodeEvent | undefined {
  if (event.type !== "session.tool.progress") return
  const data = event.data as JsonRecord
  const metadata = data.metadata
  if (!isRecord(metadata)) return

  let changed = false
  const next: JsonRecord = { ...metadata }

  if (Array.isArray(next.files)) {
    const stripped = next.files.map((item) => {
      if (!isRecord(item) || item.patch === undefined) return item
      changed = true
      const { patch: _, ...rest } = item
      return rest
    })
    if (changed) next.files = stripped
  }

  if (Array.isArray(next.toolCalls)) {
    // Keep only compact identifying input keys on older/oversized progress rows.
    const slimCalls = next.toolCalls.map((call) => {
      if (!isRecord(call)) return call
      if (!isRecord(call.input)) return call
      const picked = Object.entries(call.input).flatMap(([key, value]): Array<[string, unknown]> => {
        if (!SUMMARY_INPUT_KEYS.has(key) || typeof value !== "string") return []
        return [[key, truncateString(value, 120)]]
      })
      changed = true
      const { input: _, ...rest } = call
      return picked.length > 0 ? { ...rest, input: Object.fromEntries(picked) } : rest
    })
    // If the array itself still cannot fit, keep the latest tail window.
    const maxCalls = Math.max(1, Math.floor(maxBytes / 120))
    next.toolCalls = slimCalls.length > maxCalls ? slimCalls.slice(-maxCalls) : slimCalls
    if (slimCalls.length > maxCalls) changed = true
  }

  if (!changed) return
  return withData(event, { ...data, metadata: next })
}

function trimValue(value: unknown, limits: TrimLimits, depth: number, key?: string): unknown {
  if (typeof value === "string") {
    if (key !== undefined && PRESERVED_KEYS.has(key)) return value
    return truncateString(value, limits.maxString)
  }
  if (Array.isArray(value)) {
    if (depth >= limits.maxDepth) return value.slice(0, 1).map((item) => trimValue(item, limits, depth + 1))
    const sliced = value.slice(0, limits.maxItems)
    return sliced.map((item) => trimValue(item, limits, depth + 1))
  }
  if (isRecord(value)) {
    if (depth >= limits.maxDepth) return {}
    const entries = Object.entries(value)
    const kept: Array<[string, unknown]> = []
    for (const [k, item] of entries) {
      if (PRESERVED_KEYS.has(k) || kept.length < limits.maxKeys) {
        kept.push([k, trimValue(item, limits, depth + 1, k)])
      }
    }
    return Object.fromEntries(kept)
  }
  return value
}

function trimToolInputEnded(event: OpenCodeEvent, maxBytes: number): OpenCodeEvent | undefined {
  if (event.type !== "session.tool.input.ended") return
  const data = event.data as JsonRecord
  if (typeof data.text !== "string") return
  const budget = Math.min(16_384, Math.max(64, Math.floor(maxBytes / 2) - 512))
  if (data.text.length <= budget) return
  return withData(event, { ...data, text: truncateString(data.text, budget) })
}

export interface CompactResult {
  readonly encoded: string
  readonly bytes: number
  readonly compacted: boolean
  readonly originalBytes: number
}

/**
 * Renders an event into a wire frame bounded by `maxBytes`.
 * Normal events hit the fast path with a single serialization. Oversized events are progressively slimmed
 * (inline media stripped, progress patches/inputs trimmed, generic deep value truncation) while keeping
 * schema-valid envelopes. Returns `undefined` only if even minimal compaction cannot fit `maxBytes`.
 */
export function renderBounded(
  event: OpenCodeEvent,
  render: (event: OpenCodeEvent) => string,
  maxBytes: number,
): CompactResult | undefined {
  const initial = render(event)
  const originalBytes = Buffer.byteLength(initial)
  if (originalBytes <= maxBytes) {
    return { encoded: initial, bytes: originalBytes, compacted: false, originalBytes }
  }

  let current: OpenCodeEvent = event
  const tryCandidate = (candidate: OpenCodeEvent | undefined): CompactResult | undefined => {
    if (!candidate) return
    current = candidate
    const encoded = render(candidate)
    const bytes = Buffer.byteLength(encoded)
    if (bytes <= maxBytes) return { encoded, bytes, compacted: true, originalBytes }
    return
  }

  const afterMedia = tryCandidate(stripInlineMedia(current))
  if (afterMedia) return afterMedia

  const afterProgress = tryCandidate(slimProgressMetadata(current, maxBytes))
  if (afterProgress) return afterProgress

  const afterInput = tryCandidate(trimToolInputEnded(current, maxBytes))
  if (afterInput) return afterInput

  for (const limits of TRIM_LEVELS) {
    const trimmed = trimValue(current.data, limits, 0)
    const candidate = withData(current, trimmed)
    const encoded = render(candidate)
    const bytes = Buffer.byteLength(encoded)
    if (bytes <= maxBytes) return { encoded, bytes, compacted: true, originalBytes }
  }

  return
}
