import type {
  AttachmentMentionPart,
  FileAttachmentPart,
  ImageAttachmentPart,
  PathAttachmentPart,
  Prompt,
} from "@/composer/state"
import { createLegacyBlobReference } from "@/runtime/persistence/drafts"
import type { PromptAttachment, SessionMessageUser } from "@opencode/client/promise"
import { commentContextItem, readPromptPresentation } from "./comment-note"
import { buildPromptRequest } from "./request"
import { contextItemKey, type FileContextItem } from "./schema"
import { getFilename } from "@opencode/util/path"
import { createPathHelpers, decodeFilePath, stripFileProtocol, stripQueryAndHash } from "@/workspaces/files/path"
import { Skill } from "@opencode/schema/skill"
import { Session } from "@opencode/schema/session"
import { sessionMentions } from "@opencode/util/session-mention"

type Inline =
  | { type: "session"; start: number; end: number; value: string; id: Session.ID; title?: string }
  | {
      type: "file"
      start: number
      end: number
      value: string
      path: string
      selection?: {
        startLine: number
        endLine: number
        startChar: number
        endChar: number
      }
      url?: string
      mime?: string
      filename?: string
      description?: string
    }
  | {
      type: "agent"
      start: number
      end: number
      value: string
      name: string
    }
  | {
      type: "skill"
      start: number
      end: number
      value: string
      id: Skill.ID
      name: Skill.Name
    }
  | {
      type: "attachment"
      start: number
      end: number
      value: string
      attachmentID: string
      filename: string
      mime: string
    }

function selectionFromFileUrl(url: string): Extract<Inline, { type: "file" }>["selection"] {
  const queryIndex = url.indexOf("?")

  if (queryIndex === -1) return undefined
  const params = new URLSearchParams(url.slice(queryIndex + 1))
  const startLine = Number(params.get("start"))
  const endLine = Number(params.get("end"))

  if (!Number.isFinite(startLine) || !Number.isFinite(endLine)) return undefined

  return {
    startLine,
    endLine,
    startChar: 0,
    endChar: 0,
  }
}

// A user message or a pending inbox item: the materialized transcript row shares the inbox payload's shape.
export type PromptSource = Omit<
  Pick<SessionMessageUser, "id" | "text" | "files" | "agents" | "skills" | "metadata">,
  "files"
> & {
  files?: ReadonlyArray<PromptAttachment>
}

// Restores the composer content that produced a prompt, losing nothing it carried. File references
// without a mention return as context through extractPromptContext; unmentioned agents and skills
// return as trailing mentions, and inline files as attachments.
export function extractPromptFromMessage(
  message: PromptSource,
  opts?: { directory?: string; attachmentName?: string; sessionTitle?: (id: string) => string | undefined },
): Prompt {
  const presentation = readPromptPresentation(message.metadata)
  const text = presentation?.displayText ?? message.text
  const directory = opts?.directory
  const attachmentName = opts?.attachmentName ?? "attachment"

  const toRelative = (path: string) => {
    if (!directory) return path
    const prefix = directory.endsWith("/") ? directory : directory + "/"

    if (path.startsWith(prefix)) return path.slice(prefix.length)

    return path
  }

  const inline: Inline[] = sessionMentions(text)
    .filter((mention) => mention.text.startsWith("@session:"))
    .map((mention) => ({
      type: "session",
      start: mention.start,
      end: mention.end,
      value: mention.text,
      id: Session.ID.make(mention.id),
      title: opts?.sessionTitle?.(mention.id),
    }))

  const trailing: Inline[] = []
  const attachments: (ImageAttachmentPart | PathAttachmentPart)[] = []
  const restoredInline = new Map<string, ImageAttachmentPart>()

  for (const file of message.files ?? []) {
    const mention = file.mention
    const source = file.source
    const fileUri = "uri" in file ? file.uri : undefined
    const fileData = "data" in file ? file.data : undefined

    const uri =
      source.type === "uri"
        ? source.uri
        : fileUri !== undefined
          ? fileUri
          : fileData !== undefined
            ? `data:${file.mime};base64,${fileData}`
            : ""

    // Stored files carry their bytes or a media ref, and an empty file has empty data; only a local handoff row
    // leaves data empty because its bytes live at a blob URL.
    const stored = source.type === "inline" || !!fileData

    const dataUrl =
      source.type === "uri" && source.uri.startsWith("data:")
        ? source.uri
        : (fileUri ?? (stored ? `data:${file.mime};base64,${fileData ?? ""}` : undefined))

    const isInlineMedia =
      (file.mime.startsWith("image/") || file.mime === "application/pdf") &&
      (source.type === "inline" ||
        (source.type === "uri" && (source.uri.startsWith("data:") || source.uri.startsWith("blob:"))))

    if (mention && isInlineMedia) {
      if (!dataUrl) continue
      const key = JSON.stringify([file.mime, file.name ?? null, file.description ?? null, mention.text, dataUrl])
      const existing = restoredInline.get(key)

      const rawName = file.name ?? attachmentName
      const basename = getFilename(rawName) || rawName

      const createdImage: ImageAttachmentPart = {
        type: "image",
        id: `${message.id}:file:${attachments.length}`,
        filename: basename,
        mime: file.mime,
        blob: createLegacyBlobReference(dataUrl),
      }

      if (basename !== rawName) createdImage.sourcePath = rawName
      const image = existing ?? createdImage

      if (!existing) {
        restoredInline.set(key, image)
        attachments.push(image)
      }

      inline.push({
        type: "attachment",
        start: mention.start,
        end: mention.end,
        value: mention.text,
        attachmentID: image.id,
        filename: image.filename,
        mime: image.mime,
      })
      continue
    }

    if (mention) {
      inline.push({
        type: "file",
        start: mention.start,
        end: mention.end,
        value: mention.text,
        path: toRelative(mention.text.startsWith("@") ? mention.text.slice(1) : mention.text),
        selection: selectionFromFileUrl(uri),
        url: uri,
        mime: file.mime,
        filename: file.name,
        description: file.description,
      })
      continue
    }

    // A file reference returns as a context chip through extractPromptContext.
    if (source.type === "uri" && source.uri.startsWith("file:")) continue

    if (!dataUrl) continue
    attachments.push({
      type: "image",
      id: `${message.id}:file:${attachments.length}`,
      filename: file.name ?? attachmentName,
      mime: file.mime,
      blob: createLegacyBlobReference(dataUrl),
    })
  }

  for (const agent of message.agents ?? []) {
    const mention = agent.mention
    const part = { type: "agent" as const, name: agent.name }

    if (!mention) trailing.push({ ...part, start: -1, end: -1, value: `@${agent.name}` })

    if (mention) inline.push({ ...part, start: mention.start, end: mention.end, value: mention.text })
  }

  for (const attached of message.skills ?? []) {
    const mention = attached.mention
    const part = { type: "skill" as const, id: Skill.ID.make(attached.id), name: Skill.Name.make(attached.name) }

    if (!mention) trailing.push({ ...part, start: -1, end: -1, value: `@${attached.id}` })

    if (mention) inline.push({ ...part, start: mention.start, end: mention.end, value: mention.text })
  }

  for (const [index, file] of (presentation?.attachments ?? []).entries()) {
    const id = `${message.id}:path:${index}`
    attachments.push({
      type: "path",
      id,
      filename: file.name,
      mime: file.mime,
      path: file.path,
    })

    for (const mention of file.mentions ?? []) {
      inline.push({
        type: "attachment",
        start: mention.start,
        end: mention.end,
        value: mention.text,
        attachmentID: id,
        filename: file.name,
        mime: file.mime,
      })
    }
  }

  return buildPrompt(text, inline, trailing, attachments)
}

/**
 * The composer context a sent prompt restores: its comments, and the files it attached without a mention. Like the
 * TUI, an unmentioned file keeps its URI rather than becoming text; comment files are regenerated from the comments.
 */
export function extractPromptContext(message: PromptSource, opts?: { directory?: string }) {
  const comments = (readPromptPresentation(message.metadata)?.comments ?? []).map(commentContextItem)
  const directory = opts?.directory

  const regenerated = new Set(
    buildPromptRequest({
      prompt: [],
      context: comments.map((item) => ({ ...item, key: contextItemKey(item) })),
      images: [],
      text: "",
      sessionDirectory: directory ?? "",
    }).files.map((file) => file.uri),
  )

  const files = (message.files ?? []).flatMap((file): FileContextItem[] => {
    const source = file.source

    if (file.mention || source.type !== "uri" || !source.uri.startsWith("file:")) return []

    if (regenerated.has(source.uri)) return []

    const absolute = decodeFilePath(stripQueryAndHash(stripFileProtocol(source.uri))).replace(/^\/([A-Za-z]:)/, "$1")

    return [
      {
        type: "file",
        // The workspace root itself has no relative path, so it keeps its absolute one.
        path: (directory && createPathHelpers(() => directory).normalize(source.uri)) || absolute,
        selection: selectionFromFileUrl(source.uri),
        name: file.name,
        description: file.description,
      },
    ]
  })

  return { comments, files }
}

function buildPrompt(
  text: string,
  inline: Inline[],
  trailing: Inline[],
  attachments: (ImageAttachmentPart | PathAttachmentPart)[],
): Prompt {
  inline.sort((a, b) => {
    if (a.start !== b.start) return a.start - b.start

    return a.end - b.end
  })

  const result: Prompt = []
  let position = 0
  let cursor = 0
  let tail = ""

  const pushText = (content: string) => {
    if (!content) return
    result.push({
      type: "text",
      content,
      start: position,
      end: position + content.length,
    })
    position += content.length
    tail = content
  }

  const pushPart = (item: Inline) => {
    const content = item.type === "session" && item.title ? `@${item.title}` : item.value
    const span = { content, start: position, end: position + content.length }
    position += content.length
    tail = content

    if (item.type === "session") {
      result.push({ type: "session", id: item.id, ...span })

      return
    }

    if (item.type === "agent") {
      result.push({ type: "agent", name: item.name, ...span })

      return
    }

    if (item.type === "skill") {
      result.push({ type: "skill", id: item.id, name: item.name, ...span })

      return
    }

    if (item.type === "attachment") {
      result.push({
        type: "attachment",
        attachmentID: item.attachmentID,
        filename: item.filename,
        mime: item.mime,
        ...span,
      } satisfies AttachmentMentionPart)

      return
    }

    result.push({
      type: "file",
      path: item.path,
      selection: item.selection,
      url: item.url,
      mime: item.mime,
      filename: item.filename,
      description: item.description,
      ...span,
    } satisfies FileAttachmentPart)
  }

  // A mention whose recorded offsets no longer index the text (another client may count
  // display width) is found by its text; one missing from the text returns at the end.
  const unplaced = inline.flatMap((item) => {
    if (!item.value) return []

    const mismatch =
      item.start < cursor ||
      item.end < item.start ||
      item.end > text.length ||
      text.slice(item.start, item.end) !== item.value

    const start = mismatch ? text.indexOf(item.value, cursor) : item.start

    if (start === -1) return [item]
    pushText(text.slice(cursor, start))
    pushPart(item)
    cursor = start + item.value.length

    return []
  })

  pushText(text.slice(cursor))

  for (const item of [...unplaced, ...trailing]) {
    if (tail && !/\s$/.test(tail)) pushText(" ")
    pushPart(item)
  }

  if (result.length === 0) {
    result.push({ type: "text", content: "", start: 0, end: 0 })
  }

  return [...result, ...attachments]
}
