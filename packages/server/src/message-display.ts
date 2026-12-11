import type { SessionMessage } from "@opencode/schema/session-message"
import type { Tool } from "@opencode/schema/tool"
import { isRecord } from "@opencode/util/record"
import type { Schema } from "effect"

const TextBytes = 20_000
const RecordBytes = 32_768
const CollectionLimit = 100
const ContentLimit = 32
const DepthLimit = 4
const Marker = "\n… output truncated"
const IdentityKeys = new Set(["shellID", "sessionID", "jobID", "title", "name", "exit", "status"])

/** A response-only projection: never persist it or use it to reconstruct model context. */
export function displayMessage<Message extends SessionMessage.MediaInfo>(message: Message): Message {
  if (message.type === "compaction" && message.status === "completed") return { ...message, native: undefined }
  if (message.type !== "assistant") return message
  let truncated = false
  const content = message.content.map((part): SessionMessage.AssistantContent => {
    if (part.type !== "tool") return { ...part, native: undefined }
    const bounds = bounded()
    const state = part.state
    const projected: SessionMessage.ToolState =
      state.status === "streaming"
        ? { ...state, input: bounds.text(state.input, TextBytes) }
        : {
            ...state,
            input: bounds.record(state.input),
            ...(state.metadata ? { metadata: bounds.record(state.metadata) } : {}),
            ...(state.status === "running" ? { data: undefined } : {}),
            ...(state.status === "error"
              ? { error: { ...state.error, message: bounds.text(state.error.message, TextBytes), response: undefined } }
              : {}),
            ...("content" in state && state.content ? { content: bounds.content(state.content) } : {}),
          }
    truncated ||= bounds.truncated
    return { ...part, native: undefined, state: projected }
  })
  return {
    ...message,
    native: undefined,
    content,
    ...(truncated ? { metadata: { ...message.metadata, displayTruncated: true } } : {}),
  }
}

function bounded() {
  const result = {
    truncated: false,
    text(value: string, limit: number): string {
      if (Buffer.byteLength(value) <= limit) return value
      result.truncated = true
      const bytes = Buffer.from(value)
      let end = Math.max(0, limit - Buffer.byteLength(Marker))
      // A UTF-8 continuation byte cannot begin the omitted suffix.
      while (end > 0 && (bytes[end]! & 0xc0) === 0x80) end--
      return bytes.subarray(0, end).toString("utf8") + (limit >= Buffer.byteLength(Marker) ? Marker : "")
    },
    record(value: Readonly<Record<string, unknown>>): Record<string, Schema.Json> {
      if (fitsRecord(value)) return value
      let remaining = RecordBytes
      const visit = (value: unknown, depth: number): Schema.Json => {
        if (typeof value === "string") {
          const text = result.text(value, Math.min(TextBytes, Math.max(0, remaining)))
          remaining -= Buffer.byteLength(text)
          return text
        }
        remaining -= 8
        if (value === null || typeof value === "boolean" || typeof value === "number") return value
        if (depth === 0 || remaining <= 0) {
          result.truncated = true
          return null
        }
        if (Array.isArray(value)) {
          const output: Schema.Json[] = []
          for (const item of value) {
            if (output.length === CollectionLimit || remaining <= 0) {
              result.truncated = true
              break
            }
            output.push(visit(item, depth - 1))
          }
          return output
        }
        if (isRecord(value)) return record(value, depth - 1)
        result.truncated = true
        return null
      }
      const record = (value: Readonly<Record<string, unknown>>, depth: number): Record<string, Schema.Json> => {
        const entries = Object.entries(value).sort(
          ([a], [b]) => Number(IdentityKeys.has(b)) - Number(IdentityKeys.has(a)) || a.localeCompare(b),
        )
        const output: Array<[string, Schema.Json]> = []
        for (const [key, item] of entries) {
          const bytes = Buffer.byteLength(key)
          if (output.length === CollectionLimit || bytes >= remaining) {
            result.truncated = true
            break
          }
          remaining -= bytes
          output.push([key, visit(item, depth)])
        }
        return Object.fromEntries(output)
      }
      return record(value, DepthLimit)
    },
    content(value: readonly [Tool.Content, ...Tool.Content[]]): readonly [Tool.Content, ...Tool.Content[]] {
      let remaining = TextBytes
      const items: Tool.Content[] = []
      for (const item of value) {
        if (items.length === ContentLimit || remaining <= 0) {
          result.truncated = true
          break
        }
        if (item.type === "text") {
          const text = result.text(item.text, remaining)
          remaining = text === item.text ? remaining - Buffer.byteLength(text) : 0
          items.push({ type: "text", text })
          continue
        }
        // Inline data and oversized URIs need a full read; slicing them would produce invalid files.
        if (item.uri.startsWith("data:") || Buffer.byteLength(JSON.stringify(item)) > remaining) {
          result.truncated = true
          const text = result.text("[File omitted from display view]", remaining)
          remaining -= Buffer.byteLength(text)
          items.push({ type: "text", text })
          continue
        }
        remaining -= Buffer.byteLength(JSON.stringify(item))
        items.push(item)
      }
      const [first, ...rest] = items
      // Tool content requires a non-empty tuple, even when the display budget omits every item.
      return [first ?? { type: "text", text: Marker }, ...rest]
    },
  }
  return result
}

/** Check without sorting or copying; small records retain their identity and insertion order. */
function fitsRecord(value: Readonly<Record<string, unknown>>): value is Record<string, Schema.Json> {
  let remaining = RecordBytes
  const visit = (value: unknown, depth: number): boolean => {
    if (typeof value === "string") {
      const bytes = Buffer.byteLength(value)
      remaining -= bytes
      return bytes <= TextBytes && remaining >= 0
    }
    remaining -= 8
    if (value === null || typeof value === "boolean") return remaining >= 0
    if (typeof value === "number") return Number.isFinite(value) && remaining >= 0
    if (depth === 0 || remaining <= 0) return false
    if (Array.isArray(value)) {
      if (value.length > CollectionLimit) return false
      for (const item of value) if (remaining <= 0 || !visit(item, depth - 1)) return false
      return true
    }
    return isRecord(value) && record(value, depth - 1)
  }
  const record = (value: Readonly<Record<string, unknown>>, depth: number): boolean => {
    let count = 0
    for (const key in value) {
      if (!Object.hasOwn(value, key)) continue
      if (++count > CollectionLimit) return false
      remaining -= Buffer.byteLength(key)
      if (remaining <= 0 || !visit(value[key], depth)) return false
    }
    return true
  }
  return record(value, DepthLimit)
}
