import type { Tool } from "@opencode/schema/tool"
import { httpApi } from "./api-internal.js"
import { Media } from "./media.js"
import {
  AssistantMessage,
  type LanguageModel,
  type MediaPart,
  type Message,
  TextPart,
  ToolMessage,
  type ToolResultPart,
  UserMessage,
} from "./schema/index.js"

// Only replace known unsupported inputs. An unlisted model may still accept media on its protocol.
function marker(model: LanguageModel, type: string, name?: string) {
  const mime = type.split(";", 1)[0].trim().toLowerCase()
  const kind = mime === "application/pdf" ? "pdf" : Media.kindOf(mime)
  if (kind === "other" || kind === "document") return
  const inputs = model.modalities?.input
  const allowed = !inputs || inputs.some((input) => input === kind || input === mime || input.startsWith(`${kind}/`))
  const blocked =
    model.provider === "xai" && kind === "image" && !["image/*", "image/png", "image/jpeg", "image/webp"].includes(mime)
  if (allowed && !blocked && httpApi(model)?.protocol.supportsMedia?.(mime) !== false) return
  return `ERROR: Cannot read ${name ? `"${name}"` : kind} (this ${allowed ? "API" : "model"} does not support ${allowed ? mime : kind} input). Inform the user.`
}

function media(model: LanguageModel, part: MediaPart) {
  // Provider references (e.g. a hosted video_read file) have their own protocol semantics.
  const source = part.media.source
  if (source.type === "ref" || (source.type === "url" && /^\s*file:/i.test(source.url))) return part
  const text = marker(model, part.media.mediaType, part.filename)
  return text ? TextPart.make(text) : part
}

function tool(model: LanguageModel, part: ToolResultPart): ToolResultPart {
  const result = part.result
  if (result.type !== "content") return part
  const value = changed(result.value, (item): Tool.Content => {
    if (item.type !== "file" || /^\s*file:/i.test(item.uri)) return item
    const text = marker(model, item.mime, item.name)
    return text ? { type: "text", text } : item
  })
  return value === result.value ? part : { ...part, result: { ...result, value } }
}

/** Project only the outgoing message. The original can be replayed with a different model. */
export function inputMedia(model: LanguageModel, message: Message): Message {
  switch (message.role) {
    case "system":
      return message
    case "user": {
      const content = changed(message.content, (part) => (part.type === "media" ? media(model, part) : part))
      return content === message.content ? message : new UserMessage({ ...message, content })
    }
    case "assistant": {
      const content = changed(message.content, (part) => {
        if (part.type === "media") return media(model, part)
        return part.type === "tool-result" ? tool(model, part) : part
      })
      return content === message.content ? message : new AssistantMessage({ ...message, content })
    }
    case "tool": {
      const content = changed(message.content, (part) => tool(model, part))
      return content === message.content ? message : new ToolMessage({ ...message, content })
    }
  }
}

function changed<T>(items: readonly T[], map: (item: T) => T): readonly T[] {
  let out: T[] | undefined
  for (const [index, item] of items.entries()) {
    const next = map(item)
    if (next !== item) (out ??= items.slice())[index] = next
  }
  return out ?? items
}
