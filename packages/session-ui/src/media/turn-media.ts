import type { SessionMessageAssistant } from "@opencode/client/promise"
import { mediaMentions } from "../components/markdown-image"

/** The media files one turn's replies name in inline code, each once, in the order they are named. */
export function turnMedia(messages: readonly SessionMessageAssistant[]) {
  return [
    ...new Set(
      messages.flatMap((message) =>
        message.content.flatMap((content) => (content.type === "text" ? mediaMentions(content.text) : [])),
      ),
    ),
  ]
}
