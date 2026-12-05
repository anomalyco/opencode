export * as ToolProgress from "./tool-progress.js"

import type { Schema } from "effect"

export type ToolCallStatus = "running" | "completed" | "error"

/**
 * Row-level delta for `metadata.toolCalls` inside `session.tool.progress`.
 * Existing rows are append-only and only transition `status`; `base` guards against applying a patch
 * to a mismatched base array.
 */
export interface ToolCallsPatch {
  readonly base: number
  readonly append?: ReadonlyArray<Schema.Json>
  readonly status?: Readonly<Record<string, ToolCallStatus>>
}

export interface ProgressSnapshot {
  readonly calls: ReadonlyArray<CallRow>
  readonly filesJson: string | undefined
}

type JsonObject = Record<string, Schema.Json>

interface CallRow {
  readonly tool: string
  readonly status: ToolCallStatus
  readonly inputKey: string
}

const isJsonObject = (value: unknown): value is JsonObject =>
  typeof value === "object" && value !== null && !Array.isArray(value)

const isStatus = (value: unknown): value is ToolCallStatus =>
  value === "running" || value === "completed" || value === "error"

function parseCallRow(value: unknown): CallRow | undefined {
  if (!isJsonObject(value)) return
  if (typeof value.tool !== "string" || !isStatus(value.status)) return
  const inputKey = value.input === undefined ? "" : JSON.stringify(value.input)
  return { tool: value.tool, status: value.status, inputKey }
}

/** Captures the diffable state of a progress metadata snapshot, or undefined when it carries no `toolCalls` array. */
export function snapshotMetadata(metadata: JsonObject): ProgressSnapshot | undefined {
  if (!Array.isArray(metadata.toolCalls)) return
  const calls: CallRow[] = []
  for (const item of metadata.toolCalls) {
    const row = parseCallRow(item)
    if (!row) return
    calls.push(row)
  }
  const filesJson = metadata.files === undefined ? undefined : JSON.stringify(metadata.files)
  return { calls, filesJson }
}

/**
 * Turns a full `session.tool.progress` metadata snapshot into a row-level patch against `previous`.
 * Returns `undefined` when the array cannot be expressed as appends and status transitions, in which case
 * the caller should send the full metadata snapshot instead.
 */
export function diffMetadata(
  previous: ProgressSnapshot,
  next: JsonObject,
): { readonly metadata: JsonObject; readonly snapshot: ProgressSnapshot } | undefined {
  const snapshot = snapshotMetadata(next)
  if (!snapshot) return
  if (snapshot.calls.length < previous.calls.length) return

  const status: Record<string, ToolCallStatus> = {}
  let statusCount = 0
  for (let i = 0; i < previous.calls.length; i++) {
    const prev = previous.calls[i]!
    const curr = snapshot.calls[i]!
    if (prev.tool !== curr.tool || prev.inputKey !== curr.inputKey) return
    if (prev.status !== curr.status) {
      status[String(i)] = curr.status
      statusCount += 1
    }
  }

  const nextCalls = next.toolCalls as ReadonlyArray<Schema.Json>
  const append = nextCalls.slice(previous.calls.length)
  const patch: Record<string, Schema.Json> = { base: previous.calls.length }
  if (append.length > 0) patch.append = append
  if (statusCount > 0) patch.status = status

  const filesUnchanged = previous.filesJson !== undefined && previous.filesJson === snapshot.filesJson
  const metadata: JsonObject = {}
  for (const [key, value] of Object.entries(next)) {
    if (key === "toolCalls") continue
    if (key === "files" && filesUnchanged) continue
    metadata[key] = value
  }
  metadata.toolCallsPatch = patch
  if (filesUnchanged) metadata.filesUnchanged = true
  return { metadata, snapshot }
}

function parsePatch(value: unknown): ToolCallsPatch | undefined {
  if (!isJsonObject(value)) return
  if (typeof value.base !== "number" || !Number.isInteger(value.base) || value.base < 0) return
  const append = value.append === undefined ? undefined : Array.isArray(value.append) ? value.append : null
  if (append === null) return
  if (value.status !== undefined && !isJsonObject(value.status)) return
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
export function applyMetadata(
  previous: Readonly<Record<string, unknown>> | undefined,
  incoming: JsonObject,
): JsonObject {
  const patch = parsePatch(incoming.toolCallsPatch)
  if (!patch) return incoming

  const prevCalls = Array.isArray(previous?.toolCalls) ? (previous.toolCalls as ReadonlyArray<Schema.Json>) : []
  const nextCalls = prevCalls.slice(0, patch.base)
  if (patch.status) {
    for (const [key, status] of Object.entries(patch.status)) {
      const index = Number(key)
      if (!Number.isInteger(index) || index < 0 || index >= nextCalls.length) continue
      const row = nextCalls[index]
      if (!isJsonObject(row)) continue
      nextCalls[index] = { ...row, status }
    }
  }
  if (patch.append) {
    for (const row of patch.append) nextCalls.push(row)
  }

  const result: JsonObject = {}
  for (const [key, value] of Object.entries(incoming)) {
    if (key === "toolCallsPatch" || key === "filesUnchanged") continue
    result[key] = value
  }
  result.toolCalls = nextCalls
  if (incoming.filesUnchanged === true && result.files === undefined && previous?.files !== undefined) {
    result.files = previous.files as Schema.Json
  }
  return result
}

const MAX_TRACKED_CALLS = 128

/**
 * Stateful reducer that materializes `toolCallsPatch` progress events back into full `metadata` snapshots
 * for subscribers of a shared event stream. Bounded by `MAX_TRACKED_CALLS` so abandoned calls cannot leak.
 */
export function createMaterializer() {
  const active = new Map<string, JsonObject>()
  const keyOf = (data: { readonly sessionID: string; readonly assistantMessageID: string; readonly id: string }) =>
    `${data.sessionID}:${data.assistantMessageID}:${data.id}`

  return {
    apply<E extends { readonly type: string; readonly data?: unknown }>(event: E): E {
      if (event.type === "server.connected") {
        active.clear()
        return event
      }
      if (
        (event.type === "session.tool.success" || event.type === "session.tool.failed") &&
        isJsonObject(event.data) &&
        typeof event.data.sessionID === "string" &&
        typeof event.data.assistantMessageID === "string" &&
        typeof event.data.id === "string"
      ) {
        active.delete(
          keyOf({
            sessionID: event.data.sessionID,
            assistantMessageID: event.data.assistantMessageID,
            id: event.data.id,
          }),
        )
        return event
      }
      if (
        event.type !== "session.tool.progress" ||
        !isJsonObject(event.data) ||
        typeof event.data.sessionID !== "string" ||
        typeof event.data.assistantMessageID !== "string" ||
        typeof event.data.id !== "string" ||
        !isJsonObject(event.data.metadata)
      ) {
        return event
      }
      const key = keyOf({
        sessionID: event.data.sessionID,
        assistantMessageID: event.data.assistantMessageID,
        id: event.data.id,
      })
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
