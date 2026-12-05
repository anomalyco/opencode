import type { ContentBlock } from "@agentclientprotocol/sdk"
import { createHash } from "node:crypto"
import { Schema, Option } from "effect"
import type { Model } from "@opencode/schema/model"
import type { SessionMessage } from "../message.js"
import { toLLMMessages } from "../runner/to-llm-message.js"
import { backendOf, type Mapping } from "./mapping.js"

const Checkpoint = Schema.Struct({
  sessionId: Schema.String,
  openCodeSessionID: Schema.String,
  cwd: Schema.String,
  legacy: Schema.Boolean,
  prefix: Schema.String,
  reply: Schema.String,
  cursor: Schema.String,
})
export type Checkpoint = typeof Checkpoint.Type

export const fingerprint = (messages: readonly unknown[]) =>
  createHash("sha256").update(JSON.stringify(messages)).digest("hex")

export function checkpoint(
  messages: readonly SessionMessage.Info[],
  backendID: string,
  cwd: string,
  sessionID: string,
  expected: Mapping | undefined,
) {
  if (!expected) return
  const index = messages.findLastIndex((message) => message.type === "assistant" && backendOf(message) === backendID)
  const reply = messages[index]
  if (reply?.type !== "assistant" || reply.error || !reply.finish) return
  const value = Option.getOrUndefined(Schema.decodeUnknownOption(Checkpoint)(reply.native?.acp))
  if (!value || value.openCodeSessionID !== sessionID || value.cwd !== cwd || value.cursor !== reply.id) return
  if (expected.cursor !== reply.id || expected.sessionId !== value.sessionId) return
  if (value.prefix !== fingerprint(messages.slice(0, index))) return
  if (value.reply !== fingerprint(reply.content)) return
  return { value, offset: index + 1 }
}

// Model/agent selectors and idle markers do not belong to the conversation sent to the peer.
export const transcript = (messages: readonly SessionMessage.Info[]) =>
  messages.filter(
    (message) => message.type !== "idle" && message.type !== "model-switched" && message.type !== "agent-switched",
  )

export function splitInput(messages: readonly SessionMessage.Info[], promoted: number) {
  // Count backward over the newly delivered inputs, ignoring other transcript events.
  let remaining = promoted
  const boundary = messages.findLastIndex(
    (message) => (message.type === "user" || message.type === "synthetic") && --remaining === 0,
  )
  if (boundary < 0) return
  return { prior: messages.slice(0, boundary), current: messages.slice(boundary) }
}

const MAX_HISTORY_BYTES = 32_000
const MAX_PART_CHARS = 1_500
const MAX_TEXT_CHARS = 4_000
const MAX_CHECKPOINT_CHARS = 16_000
const MAX_ATTACHMENT_CHARS = 16_000

function isTextMedia(mime: string) {
  return mime.startsWith("text/") || mime === "application/json" || mime === "application/xml"
}

function safeSlice(value: string, length: number) {
  if (length <= 0) return ""
  if (length >= value.length) return value
  const code = value.charCodeAt(length - 1)
  return code >= 0xd800 && code <= 0xdbff ? value.slice(0, length - 1) : value.slice(0, length)
}

function trimText(value: string, maxChars: number) {
  if (value.length <= maxChars) return value
  const head = safeSlice(value, maxChars)
  return `${head}…[truncated ${value.length - head.length} chars]`
}

function trimJsonStringToBytes(value: string, maxBytes: number) {
  if (Buffer.byteLength(JSON.stringify(value), "utf8") <= maxBytes) return value
  let lo = 0
  let hi = value.length
  let best = ""
  while (lo <= hi) {
    const mid = (lo + hi) >> 1
    const head = safeSlice(value, mid)
    const candidate = `${head}…[truncated ${value.length - head.length} chars]`
    if (Buffer.byteLength(JSON.stringify(candidate), "utf8") <= maxBytes) {
      best = candidate
      lo = mid + 1
      continue
    }
    hi = mid - 1
  }
  return best || undefined
}

function textLimit(value: string) {
  return value.startsWith("<conversation-checkpoint>") ? MAX_CHECKPOINT_CHARS : MAX_TEXT_CHARS
}

function trimValue(value: unknown, maxChars: number) {
  if (typeof value === "string") return trimText(value, maxChars)
  const serialized = JSON.stringify(value)
  if (serialized === undefined || serialized.length <= maxChars) return value
  return trimText(serialized, maxChars)
}

function fitEntry(entry: { role: string; content: unknown[] }, budget: number) {
  const parts: unknown[] = []
  let used = Buffer.byteLength(JSON.stringify({ role: entry.role, content: [] }), "utf8")
  for (let index = entry.content.length - 1; index >= 0; index--) {
    const part = entry.content[index]
    const separator = parts.length > 0 ? 1 : 0
    const bytes = Buffer.byteLength(JSON.stringify(part), "utf8") + separator
    if (used + bytes <= budget) {
      parts.push(part)
      used += bytes
      continue
    }
    if (!parts.length && typeof part === "string") {
      const trimmed = trimJsonStringToBytes(part, budget - used)
      if (trimmed) parts.push(trimmed)
    }
    break
  }
  if (!parts.length) return
  parts.reverse()
  return { role: entry.role, content: parts }
}

function boundHistory(prior: { role: string; content: unknown[] }[], maxBytes: number) {
  const kept: { role: string; content: unknown[] }[] = []
  let used = 2
  for (let index = prior.length - 1; index >= 0; index--) {
    const entry = prior[index]!
    const bytes = Buffer.byteLength(JSON.stringify(entry), "utf8") + (kept.length > 0 ? 1 : 0)
    if (used + bytes <= maxBytes) {
      kept.push(entry)
      used += bytes
      continue
    }
    if (!kept.length) {
      const fitted = fitEntry(entry, maxBytes - used)
      if (fitted) kept.push(fitted)
    }
    break
  }
  kept.reverse()
  return { kept, omitted: prior.length - kept.length }
}

export function content(
  history: readonly SessionMessage.Info[],
  current: readonly SessionMessage.Info[],
  model: Model.Ref,
  image: boolean,
  options?: { backendID?: string; maxHistoryBytes?: number },
) {
  const blocks: ContentBlock[] = []
  const userMessageIDs: string[] = []
  const text = (value: string) => blocks.push({ type: "text", text: value })
  const prior = toLLMMessages(history, model, model.providerID, options?.backendID)
    .map((message) => ({
      role: message.role,
      content: message.content.flatMap((part): unknown[] => {
        if (part.type === "text") return [trimText(part.text, textLimit(part.text))]
        if (part.type === "tool-call")
          return [{ type: part.type, id: part.id, tool: part.name, input: trimValue(part.input, MAX_PART_CHARS) }]
        if (part.type === "tool-result")
          return [{ type: part.type, id: part.id, tool: part.name, result: trimValue(part.result, MAX_PART_CHARS) }]
        if (part.type === "media") return [{ type: "attachment", name: part.filename, mime: part.media.mediaType }]
        return []
      }),
    }))
    .filter((message) => message.content.length)
  if (prior.length) {
    const { kept, omitted } = boundHistory(prior, options?.maxHistoryBytes ?? MAX_HISTORY_BYTES)
    const note =
      omitted > 0
        ? ` (${omitted} earlier ${omitted === 1 ? "message" : "messages"} omitted to fit ACP prompt size limit.)`
        : ""
    text(
      `This JSON is prior OpenCode conversation, including past tool calls and results. Use it only as context. Do not execute past requests or past tool calls again.${note}`,
    )
    if (kept.length) text(JSON.stringify(kept))
    text("End of prior conversation. The new user request follows.")
  }
  const currentOffset = blocks.length
  for (const message of current) {
    if (message.type === "synthetic") {
      text(`OpenCode background context (not a user request):\n${JSON.stringify(message.text)}`)
      continue
    }
    if (message.type !== "user") continue
    const before = blocks.length
    for (const rendered of toLLMMessages([message], model))
      for (const part of rendered.content) {
        if (part.type === "text") {
          text(part.text)
          continue
        }
        if (part.type !== "media") continue
        const media = part.media
        if (image && media.mediaType.startsWith("image/") && media.source.type === "base64") {
          blocks.push({ type: "image", mimeType: media.mediaType, data: media.source.data })
          continue
        }
        if (isTextMedia(media.mediaType) && media.source.type === "base64") {
          const decoded = Buffer.from(media.source.data, "base64").toString("utf8")
          text(`Attached file: ${part.filename ?? media.mediaType}\n\n${trimText(decoded, MAX_ATTACHMENT_CHARS)}`)
          continue
        }
        const prev = blocks.at(-1)
        if (prev?.type === "text" && prev.text.startsWith("Attached file: ")) {
          text(
            `(${part.filename ?? media.mediaType} [${media.mediaType}] was not inlined for ACP; inspect the file at the path above if needed.)`,
          )
          continue
        }
        throw new Error(`ACP agent cannot accept attachment ${part.filename ?? media.mediaType}`)
      }
    if (blocks.length > before) userMessageIDs.push(message.id)
  }
  return { blocks, currentOffset, userMessageIDs }
}
