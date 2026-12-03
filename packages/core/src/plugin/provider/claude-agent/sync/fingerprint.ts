export * as Fingerprint from "./fingerprint.js"

import { createHash } from "node:crypto"
import type { LanguageModelV3Message, LanguageModelV3Prompt } from "@ai-sdk/provider"
import { TOOL_MEDIA_ATTACHED } from "../../../../aisdk.js"
import { IMAGE_REMOVED } from "../../../../session/model-request.js"

export interface Group {
  readonly hash: string
  /** The hash without images or their placeholders, which OpenCode swaps when it bounds a request's images. */
  readonly stable: string
  readonly role: "user" | "assistant" | "tool"
  readonly start: number
  readonly end: number
}

function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`
  if (value !== null && typeof value === "object") {
    const object = value as Record<string, unknown>
    const fields: string[] = []
    for (const key of Object.keys(object).sort()) {
      if (object[key] !== undefined) fields.push(`${JSON.stringify(key)}:${canonical(object[key])}`)
    }
    return `{${fields.join(",")}}`
  }
  return JSON.stringify(value) ?? "null"
}

function hash(value: unknown) {
  return createHash("sha256").update(canonical(value)).digest("hex")
}

// opencode sends thinking and provider options differently depending on the target model, so they don't count.
function visible(message: Exclude<LanguageModelV3Message, { role: "system" }>) {
  const parts: unknown[] = []
  let text = ""
  for (const part of message.content) {
    if (part.type === "reasoning") continue
    if (part.type === "text") {
      text += part.text
      continue
    }
    if (text) parts.push({ type: "text", text })
    text = ""
    if (part.type === "file") {
      const data =
        part.data instanceof URL
          ? part.data.href
          : typeof part.data === "string"
            ? part.data
            : Buffer.from(part.data).toString("base64")
      parts.push({ type: part.type, mediaType: part.mediaType, data })
      continue
    }
    if (part.type === "tool-call") {
      parts.push({ type: part.type, id: part.toolCallId, name: part.toolName, input: part.input })
      continue
    }
    if (part.type === "tool-result") {
      const output = { ...part.output }
      if ("providerOptions" in output) delete output.providerOptions
      if (output.type === "content") {
        output.value = output.value.map((part) => {
          const item = { ...part }
          delete item.providerOptions
          return item
        })
      }
      parts.push({ type: part.type, id: part.toolCallId, name: part.toolName, output })
    }
  }
  if (text) parts.push({ type: "text", text })
  return parts
}

const isImage = (mediaType: string | undefined) => mediaType?.toLowerCase().startsWith("image/") === true
const isPlaceholder = (text: string | undefined) => text === IMAGE_REMOVED || text === TOOL_MEDIA_ATTACHED

// OpenCode replaces old images with a placeholder to bound each request (`boundImages`). Claude Code already holds them,
// so the swap must not read as a history change; any other edit still does.
function withoutImages(message: Exclude<LanguageModelV3Message, { role: "system" }>) {
  const parts: unknown[] = []
  for (const part of visible(message) as Array<{ type: string; text?: string; mediaType?: string; output?: any }>) {
    if (part.type === "file" && isImage(part.mediaType)) continue
    if (part.type === "text") {
      const text = part.text!.replaceAll(IMAGE_REMOVED, "")
      if (text) parts.push({ type: "text", text })
      continue
    }
    if (part.type !== "tool-result") {
      parts.push(part)
      continue
    }
    const output = part.output
    const items: Array<{ type: string; text?: string; mediaType?: string }> =
      output.type === "content"
        ? output.value
        : [output.type === "text" ? { type: "text", text: output.value } : output]
    const kept = items.filter((item) => {
      if (item.type === "image-data" || item.type === "image-url") return false
      if (item.type === "file-data" && isImage(item.mediaType)) return false
      return !(item.type === "text" && isPlaceholder(item.text))
    })
    parts.push({ ...part, output: kept })
  }
  return parts
}

/** Whether a saved checkpoint matches a group. Checkpoints saved before `stable` existed compare by `hash`. */
export function same(
  saved: { readonly hash: string; readonly stable?: string },
  group: Omit<Group, "role" | "start" | "end">,
) {
  return saved.stable === undefined ? saved.hash === group.hash : saved.stable === group.stable
}

// OpenCode lowers tool attachments into this separate user message.
export function isToolMedia(message: LanguageModelV3Message) {
  return (
    message.role === "user" &&
    message.content.length > 1 &&
    message.content[0]?.type === "text" &&
    message.content[0].text === "Attached media from tool result:" &&
    message.content.slice(1).every((part) => part.type === "file")
  )
}

export function groups(
  prompt: LanguageModelV3Prompt,
  prefix: readonly { readonly hash: string; readonly stable?: string }[] = [],
): Group[] {
  const groups: Group[] = []
  let i = 0
  while (i < prompt.length) {
    const message = prompt[i]!
    const start = i
    i++
    if (message.role === "system") continue
    const parts = visible(message)
    if (parts.length === 0) continue
    const members = [hash(parts)]
    const stable = [hash(withoutImages(message))]
    if (message.role === "user") {
      while (i < prompt.length) {
        // A submitted input remains a boundary even when a later user message arrives without a visible reply.
        const checkpoint = prefix[groups.length]
        if (
          checkpoint &&
          same(checkpoint, {
            hash: hash({ role: message.role, members: members.toSorted() }),
            stable: hash({ role: message.role, members: stable.toSorted() }),
          })
        )
          break
        const next = prompt[i]!
        if (next.role !== "user") break
        members.push(hash(visible(next)))
        stable.push(hash(withoutImages(next)))
        i++
      }
      members.sort()
      stable.sort()
    }
    if (message.role === "tool") {
      const next = prompt[i]
      // Left out of the stable hash: it holds only images, and goes away once they are all replaced.
      if (next && next.role === "user" && isToolMedia(next)) {
        members.push(hash(visible(next)))
        i++
      }
    }
    groups.push({
      hash: hash({ role: message.role, members }),
      stable: hash({ role: message.role, members: stable }),
      role: message.role,
      start,
      end: i,
    })
  }
  return groups
}
