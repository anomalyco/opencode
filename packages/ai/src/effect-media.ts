export * as Media from "./effect-media.js"

import { supports, type UnsupportedMedia } from "./media.js"
import type { Model } from "./model.js"
import {
  AssistantMessage,
  TextPart,
  ToolMessage,
  UserMessage,
  type MediaPart,
  type Message,
  type ToolResultPart,
} from "./schema/messages.js"

// Kept outside `media.ts` so constructing `UserMessage`/`AssistantMessage`/`ToolMessage` does not cycle with
// `schema/messages.ts`, which imports `Media.AssetSchema` and `Media.make`.
export * from "./media.js"

const mapChanged = <A>(items: ReadonlyArray<A>, fn: (item: A) => A): ReadonlyArray<A> => {
  let next: Array<A> | undefined
  for (let i = 0; i < items.length; i++) {
    const item = items[i]
    const updated = fn(item)
    if (updated !== item && next === undefined) next = items.slice(0, i)
    if (next !== undefined) next.push(updated)
  }
  return next ?? items
}

/**
 * Replace media parts and tool-result file items that `model` does not support with text parts. Returns the original
 * array and unchanged message/part references when nothing is replaced.
 */
export const replaceUnsupported = (
  messages: ReadonlyArray<Message>,
  model: Pick<Model, "api" | "modalities">,
  format?: (info: UnsupportedMedia) => string,
): ReadonlyArray<Message> => {
  const label = (mediaType: string, filename: string | undefined) =>
    format?.({ mediaType, filename }) ?? `[Unsupported ${mediaType} omitted]`
  const media = (part: MediaPart): MediaPart | TextPart =>
    supports(model, part.media.mediaType) ? part : TextPart.make(label(part.media.mediaType, part.filename))
  const toolResult = (part: ToolResultPart): ToolResultPart => {
    if (part.result.type !== "content") return part
    const result = part.result
    const value = mapChanged(result.value, (item) =>
      item.type === "file" && !supports(model, item.mime)
        ? { type: "text" as const, text: label(item.mime, item.name) }
        : item,
    )
    return value === result.value ? part : { ...part, result: { ...result, value } }
  }
  return mapChanged(messages, (message) => {
    switch (message.role) {
      case "system":
        return message
      case "user": {
        const content = mapChanged(message.content, (part) => (part.type === "media" ? media(part) : part))
        return content === message.content ? message : new UserMessage({ ...message, content })
      }
      case "assistant": {
        const content = mapChanged(message.content, (part) => {
          if (part.type === "media") return media(part)
          return part.type === "tool-result" ? toolResult(part) : part
        })
        return content === message.content ? message : new AssistantMessage({ ...message, content })
      }
      case "tool": {
        const content = mapChanged(message.content, toolResult)
        return content === message.content ? message : new ToolMessage({ ...message, content })
      }
    }
  })
}
