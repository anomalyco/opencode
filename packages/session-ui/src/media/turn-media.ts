import type { SessionMessageAssistant } from "@opencode/client/promise"
import { mediaMentions } from "../components/markdown-image"

/**
 * Whether two paths name one file. Agents give a file absolute in one place and relative in another, so a path that
 * ends another at a folder boundary is the same file. A bare name only matches itself or a path ending in it.
 */
export function sameMediaFile(a: string, b: string) {
  const left = a.replace(/\\/g, "/").replace(/^\.\//, "")
  const right = b.replace(/\\/g, "/").replace(/^\.\//, "")

  return left === right || left.endsWith(`/${right}`) || right.endsWith(`/${left}`)
}

/**
 * The media files one turn's replies name in inline code, each once, in the order they are named. Files that `shown`,
 * a reply's Markdown, already names are left out.
 */
export function turnMedia(messages: readonly SessionMessageAssistant[], shown = "") {
  const skip = mediaMentions(shown)

  return messages
    .flatMap((message) =>
      message.content.flatMap((content) => (content.type === "text" ? mediaMentions(content.text) : [])),
    )
    .filter(
      (path, index, all) =>
        !skip.some((other) => sameMediaFile(other, path)) &&
        !all.slice(0, index).some((other) => sameMediaFile(other, path)),
    )
}
