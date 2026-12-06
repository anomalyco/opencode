export * as ToolProgress from "./tool-progress.js"

type JsonRecord = Record<string, unknown>
type ToolCallStatus = "running" | "completed" | "error"

const isRecord = (value: unknown): value is JsonRecord =>
  typeof value === "object" && value !== null && !Array.isArray(value)

const isStatus = (value: unknown): value is ToolCallStatus =>
  value === "running" || value === "completed" || value === "error"

interface ParsedPatch {
  readonly base: number
  readonly append?: ReadonlyArray<unknown>
  readonly status?: Readonly<Record<string, ToolCallStatus>>
}

function parsePatch(value: unknown): ParsedPatch | undefined {
  if (!isRecord(value)) return
  if (typeof value.base !== "number" || !Number.isInteger(value.base) || value.base < 0) return
  const append = value.append === undefined ? undefined : Array.isArray(value.append) ? value.append : null
  if (append === null) return
  if (value.status !== undefined && !isRecord(value.status)) return
  const status: Record<string, ToolCallStatus> = {}
  if (value.status !== undefined) {
    for (const [key, item] of Object.entries(value.status)) {
      if (!isStatus(item)) return
      status[key] = item
    }
  }
  return {
    base: value.base,
    ...(append === undefined ? {} : { append }),
    ...(value.status === undefined ? {} : { status }),
  }
}

/**
 * Applies a `session.tool.progress` metadata payload onto the previously materialized metadata for the same tool call.
 * Full snapshots (without `toolCallsPatch`) pass through unchanged for backward compatibility.
 */
export function applyMetadata(previous: JsonRecord | undefined, incoming: JsonRecord): JsonRecord {
  const patch = parsePatch(incoming.toolCallsPatch)
  if (!patch) return incoming

  const prevCalls = Array.isArray(previous?.toolCalls) ? previous.toolCalls : []
  const nextCalls = prevCalls.slice(0, patch.base)
  if (patch.status) {
    for (const [key, status] of Object.entries(patch.status)) {
      const index = Number(key)
      if (!Number.isInteger(index) || index < 0 || index >= nextCalls.length) continue
      const row = nextCalls[index]
      if (!isRecord(row)) continue
      nextCalls[index] = { ...row, status }
    }
  }
  if (patch.append) {
    for (const row of patch.append) nextCalls.push(row)
  }

  const result: JsonRecord = {}
  for (const [key, value] of Object.entries(incoming)) {
    if (key === "toolCallsPatch" || key === "filesUnchanged") continue
    result[key] = value
  }
  result.toolCalls = nextCalls
  if (incoming.filesUnchanged === true && result.files === undefined && previous?.files !== undefined) {
    result.files = previous.files
  }
  return result
}

const MAX_TRACKED_CALLS = 128

/**
 * Stateful reducer that materializes `toolCallsPatch` progress events back into full `metadata` snapshots
 * for subscribers of a shared event stream. Bounded by `MAX_TRACKED_CALLS` so abandoned calls cannot leak.
 */
export function createMaterializer() {
  const active = new Map<string, JsonRecord>()
  const keyOf = (sessionID: string, assistantMessageID: string, id: string) => `${sessionID}:${assistantMessageID}:${id}`

  return {
    apply<E extends { readonly type: string; readonly data?: unknown }>(event: E): E {
      if (event.type === "server.connected") {
        active.clear()
        return event
      }
      if (
        (event.type === "session.tool.success" || event.type === "session.tool.failed") &&
        isRecord(event.data) &&
        typeof event.data.sessionID === "string" &&
        typeof event.data.assistantMessageID === "string" &&
        typeof event.data.id === "string"
      ) {
        active.delete(keyOf(event.data.sessionID, event.data.assistantMessageID, event.data.id))
        return event
      }
      if (
        event.type !== "session.tool.progress" ||
        !isRecord(event.data) ||
        typeof event.data.sessionID !== "string" ||
        typeof event.data.assistantMessageID !== "string" ||
        typeof event.data.id !== "string" ||
        !isRecord(event.data.metadata)
      ) {
        return event
      }
      const key = keyOf(event.data.sessionID, event.data.assistantMessageID, event.data.id)
      const metadata = applyMetadata(active.get(key), event.data.metadata)
      active.delete(key)
      active.set(key, metadata)
      if (active.size > MAX_TRACKED_CALLS) {
        const oldest = active.keys().next().value
        if (oldest !== undefined) active.delete(oldest)
      }
      if (metadata === event.data.metadata) return event
      return { ...event, data: { ...event.data, metadata } }
    },
    clear() {
      active.clear()
    },
  }
}
