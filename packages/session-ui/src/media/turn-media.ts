import type { SessionMessageAssistant } from "@opencode/client/promise"
import { mediaMentions, sameMediaFile } from "../components/markdown-image"
import { currentToolImages } from "../message/current-tool-state"

/**
 * The media files one turn's replies name in inline code, each once, in the order they are named. Files that `shown`,
 * a reply's Markdown, already names are left out, and so are those in `skip`.
 */
export function turnMedia(messages: readonly SessionMessageAssistant[], shown = "", skip: readonly string[] = []) {
  const hidden = [...mediaMentions(shown), ...skip]

  return messages
    .flatMap((message) =>
      message.content.flatMap((content) => (content.type === "text" ? mediaMentions(content.text) : [])),
    )
    .filter(
      (path, index, all) =>
        !hidden.some((other) => sameMediaFile(other, path)) &&
        !all.slice(0, index).some((other) => sameMediaFile(other, path)),
    )
}

/** The named images one turn's tool calls returned, which show as thumbnails under those calls. */
export function turnToolMedia(messages: readonly SessionMessageAssistant[]) {
  return messages.flatMap((message) =>
    message.content.flatMap((content) =>
      content.type === "tool" ? currentToolImages(content).flatMap((image) => image.name || []) : [],
    ),
  )
}
