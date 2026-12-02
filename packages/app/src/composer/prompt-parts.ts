import type { AttachmentMentionPart, ContentPart, ImageAttachmentPart, PathAttachmentPart, Prompt } from "./state"
import { parseSessionMention, serializeSessionMention } from "@opencode/util/session-mention"

export function serializePrompt(prompt: Prompt): Prompt {
  // Editor offsets measure titles; wire offsets measure stable session tokens.
  let offset = 0

  return prompt.map((part) => {
    if (!("content" in part)) return part
    const mention = part.type === "session" ? parseSessionMention(part.id) : undefined
    const content = mention ? serializeSessionMention(mention) : part.content

    const next = {
      ...part,
      content,
      start: part.start + offset,
      end: part.end + offset + content.length - part.content.length,
    }

    offset += content.length - part.content.length

    return next
  })
}

/** Parts that sit beside the text rather than inside it. */
export function isAttachment(part: ContentPart): part is ImageAttachmentPart | PathAttachmentPart {
  return part.type === "image" || part.type === "path"
}

/** Assigns each attachment a unique mention name, suffixing duplicates before the file extension. */
export function attachmentMentionLabels(attachments: readonly (ImageAttachmentPart | PathAttachmentPart)[]) {
  const taken = new Set(attachments.map((attachment) => attachment.filename))
  const seen = new Set<string>()

  return new Map(
    attachments.map((attachment) => {
      if (!seen.has(attachment.filename)) {
        seen.add(attachment.filename)

        return [attachment.id, attachment.filename] as const
      }

      const dot = attachment.filename.lastIndexOf(".")
      const stem = dot > 0 ? attachment.filename.slice(0, dot) : attachment.filename
      const ext = dot > 0 ? attachment.filename.slice(dot) : ""
      let suffix = 2

      while (taken.has(`${stem}-${suffix}${ext}`)) suffix++
      const label = `${stem}-${suffix}${ext}`
      taken.add(label)
      seen.add(label)

      return [attachment.id, label] as const
    }),
  )
}

/** Inserts an inline mention for `attachment` at `cursor`, adding surrounding spaces only where needed. */
export function insertAttachmentMention(
  prompt: Prompt,
  cursor: number,
  attachment: ImageAttachmentPart | PathAttachmentPart,
) {
  const inline = prompt.filter((part) => !isAttachment(part))
  const attachments = prompt.filter(isAttachment)
  const label = attachmentMentionLabels(attachments).get(attachment.id) ?? attachment.filename

  const mention: AttachmentMentionPart = {
    type: "attachment",
    attachmentID: attachment.id,
    filename: attachment.filename,
    mime: attachment.mime,
    content: `@${label}`,
    start: 0,
    end: 0,
  }

  const text = inline.map((part) => part.content).join("")
  const pos = Math.max(0, Math.min(cursor, text.length))
  const beforeChar = pos > 0 ? text[pos - 1] : undefined
  const afterChar = pos < text.length ? text[pos] : undefined
  const leadingSpace = beforeChar !== undefined && !/\s/.test(beforeChar)
  const trailingSpace = afterChar === undefined || !/\s/.test(afterChar)

  const inserted: Exclude<ContentPart, ImageAttachmentPart | PathAttachmentPart>[] = [
    ...(leadingSpace ? [{ type: "text" as const, content: " ", start: 0, end: 0 }] : []),
    mention,
    ...(trailingSpace ? [{ type: "text" as const, content: " ", start: 0, end: 0 }] : []),
  ]

  let offset = 0
  let placed = false

  const nextInline = inline.flatMap<Exclude<ContentPart, ImageAttachmentPart | PathAttachmentPart>>((part) => {
    const start = offset
    const end = start + part.content.length
    offset = end

    if (placed) return [part]

    if (part.type === "text" && pos >= start && pos <= end) {
      placed = true
      const before = part.content.slice(0, pos - start)
      const after = part.content.slice(pos - start)

      return [
        ...(before ? [{ type: "text" as const, content: before, start: 0, end: 0 }] : []),
        ...inserted,
        ...(after ? [{ type: "text" as const, content: after, start: 0, end: 0 }] : []),
      ]
    }

    if (pos > start) return [part]
    placed = true

    return [...inserted, part]
  })

  if (!placed) nextInline.push(...inserted)

  const merged = nextInline.reduce<Exclude<ContentPart, ImageAttachmentPart | PathAttachmentPart>[]>((acc, part) => {
    const previous = acc.at(-1)

    if (part.type === "text" && previous?.type === "text") {
      acc[acc.length - 1] = { ...previous, content: previous.content + part.content }

      return acc
    }

    acc.push(part)

    return acc
  }, [])

  let cursorOffset = 0

  const normalized = merged.map((part) => {
    const next = { ...part, start: cursorOffset, end: cursorOffset + part.content.length }
    cursorOffset = next.end

    return next
  })

  const nextCursor = pos + (leadingSpace ? 1 : 0) + mention.content.length + (trailingSpace ? 1 : 0)

  return { prompt: [...normalized, ...attachments] satisfies Prompt, cursor: nextCursor }
}

export function clonePrompt(prompt: Prompt): Prompt {
  return prompt.map((part) =>
    part.type === "file" ? { ...part, selection: part.selection ? { ...part.selection } : undefined } : { ...part },
  )
}

export function promptLength(prompt: Prompt) {
  return prompt.reduce((length, part) => length + ("content" in part ? part.content.length : 0), 0)
}

export function appendPrompt(prompt: Prompt, following: Prompt): Prompt {
  const start = promptLength(prompt)
  const offset = start + 2

  return [
    ...clonePrompt(prompt),
    { type: "text", content: "\n\n", start, end: offset },
    ...clonePrompt(following).map((part) =>
      isAttachment(part) ? part : { ...part, start: part.start + offset, end: part.end + offset },
    ),
  ]
}
