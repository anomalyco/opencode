import type { SessionMessageAssistantTool, SessionMessageUser } from "@opencode/client/promise"
import { deduplicateVisibleImages } from "../prompt/attachment"
import { toolDisplayContent } from "../util/tool-display"
import type { StreamCommit } from "./types"

export type ImageCommit = StreamCommit & { messageID: string; partID: string }

export function userImageCommits(messageID: string, files: SessionMessageUser["files"]): ImageCommit[] {
  return deduplicateVisibleImages(files ?? [])
    .filter((file) => file.mime.startsWith("image/"))
    .map((file, index) => ({
      kind: "user",
      source: "system",
      text: file.name ?? file.mention?.text ?? `[Image ${index + 1}]`,
      image: `data:${file.mime};base64,${file.data}`,
      phase: "final",
      messageID,
      partID: `image:${index}`,
    }))
}

export function toolImageCommits(part: SessionMessageAssistantTool, messageID: string): ImageCommit[] {
  return toolDisplayContent(part.state)
    .flatMap((content) =>
      content.type === "file" && content.mime.startsWith("image/") && content.uri.startsWith("data:image/")
        ? [content]
        : [],
    )
    .map((content, index) => ({
      kind: "tool",
      source: "tool",
      text: content.name ?? `[Image ${index + 1}]`,
      image: content.uri,
      phase: "final",
      messageID,
      partID: `prt_${part.id}:image:${index}`,
    }))
}

// Scrollback rows are static, so with rich media a video gets a one-line caption after the images instead of a player.
export function userMediaCommits(messageID: string, files: SessionMessageUser["files"], richMedia?: boolean) {
  const images = userImageCommits(messageID, files)
  if (!richMedia) return images
  return images.concat(
    (files ?? [])
      .filter((file) => file.mime.startsWith("video/"))
      .map((file, index) => videoCommit("user", messageID, `video:${index}`, file.name ?? file.mention?.text)),
  )
}

export function toolMediaCommits(part: SessionMessageAssistantTool, messageID: string, richMedia?: boolean) {
  const images = toolImageCommits(part, messageID)
  if (!richMedia) return images
  return images.concat(
    toolDisplayContent(part.state)
      .flatMap((content) => (content.type === "file" && content.mime.startsWith("video/") ? [content] : []))
      .map((content, index) =>
        videoCommit("tool", messageID, `prt_${part.id}:video:${index}`, content.name ?? undefined),
      ),
  )
}

function videoCommit(kind: "user" | "tool", messageID: string, partID: string, name: string | undefined): ImageCommit {
  const text = name ? `▶ ${name} · video` : "▶ video"
  return { kind, source: kind === "user" ? "system" : "tool", text, video: true, phase: "final", messageID, partID }
}
