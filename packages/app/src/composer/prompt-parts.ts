import type { PromptAttachmentReference } from "./comment-note"
import type { AttachmentMentionPart, ContentPart, ImageAttachmentPart, PathAttachmentPart, Prompt } from "./state"
import { parseSessionMention, serializeSessionMention } from "@opencode/util/session-mention"

export type InlinePart = Exclude<ContentPart, ImageAttachmentPart | PathAttachmentPart>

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

export function mergeAdjacentText(prompt: Prompt): Prompt {
  return prompt.reduce<Prompt>((merged, part) => {
    const previous = merged.at(-1)

    if (part.type === "text" && previous?.type === "text") {
      merged[merged.length - 1] = { ...previous, content: previous.content + part.content }

      return merged
    }

    merged.push(part)

    return merged
  }, [])
}

/**
 * Removes an attachment with every mention of it. Inserting a mention pads it with spaces, so removing one also takes
 * back the space after it when the text before it already ends in one (or the prompt starts there). `cursor` moves
 * back by the characters removed before it.
 */
export function removeAttachmentParts(prompt: Prompt, id: string, cursor: number) {
  const mentioned = (part: ContentPart) => part.type === "attachment" && part.attachmentID === id
  const remaining = prompt.filter((part) => !isAttachment(part) || part.id !== id)

  if (!remaining.some(mentioned)) return { prompt: remaining, cursor }
  const parts: Prompt = []
  let last: string | undefined
  let trim = false
  // Where each part started in the prompt before removal, and how much of the removed text lay before the cursor.
  let position = 0
  let shift = 0

  const remove = (length: number) => {
    shift += Math.max(0, Math.min(length, cursor - position))
  }

  for (const part of remaining) {
    if (isAttachment(part)) {
      parts.push(part)
      continue
    }

    if (mentioned(part)) {
      remove(part.content.length)
      position += part.content.length
      trim = last === undefined || /\s/.test(last)
      continue
    }

    const trimmed = trim && part.type === "text" && part.content.startsWith(" ")
    const content = trimmed ? part.content.slice(1) : part.content
    trim = false

    if (trimmed) remove(1)
    position += part.content.length

    if (!content && part.type === "text") continue
    parts.push(content === part.content ? part : { ...part, content })
    last = content.at(-1) ?? last
  }

  const merged = mergeAdjacentText(parts)

  return { prompt: merged, cursor: Math.min(Math.max(0, cursor - shift), promptLength(merged)) }
}

export function withOffsets(prompt: Prompt): Prompt {
  let offset = 0

  return prompt.map((part) => {
    if (isAttachment(part)) return part
    const next = { ...part, start: offset, end: offset + part.content.length }
    offset = next.end

    return next
  })
}

export function collectAttachmentMentions(prompt: Prompt) {
  const result = new Map<string, { start: number; end: number; text: string }[]>()

  for (const part of prompt) {
    if (part.type !== "attachment") continue
    const list = result.get(part.attachmentID) ?? []
    list.push({ start: part.start, end: part.end, text: part.content })
    result.set(part.attachmentID, list)
  }

  return result
}

export function pathAttachmentReferences(
  prompt: Prompt,
  mentions: ReadonlyMap<string, { start: number; end: number; text: string }[]>,
) {
  return prompt.flatMap((part): PromptAttachmentReference[] => {
    if (part.type !== "path") return []
    const list = mentions.get(part.id)
    const reference: PromptAttachmentReference = { name: part.filename, mime: part.mime, path: part.path }

    if (list?.length) reference.mentions = list

    return [reference]
  })
}

/**
 * Assigns each attachment a unique mention name, preserving labels already used by existing pills for that
 * attachment and suffixing duplicates before the file extension without colliding with existing names or pills.
 */
export function attachmentMentionLabels(
  attachments: readonly (ImageAttachmentPart | PathAttachmentPart)[],
  existingMentions: readonly AttachmentMentionPart[] = [],
) {
  const locked = new Map<string, string>()
  const seen = new Set<string>()
  const taken = new Set(attachments.map((attachment) => attachment.filename))

  for (const part of existingMentions) {
    const name = part.content.startsWith("@") ? part.content.slice(1) : part.content

    if (!name) continue

    if (!locked.has(part.attachmentID)) locked.set(part.attachmentID, name)
    seen.add(name)
    taken.add(name)
  }

  return new Map(
    attachments.map((attachment) => {
      const existing = locked.get(attachment.id)

      if (existing) return [attachment.id, existing] as const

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

/** Inserts an inline mention for `attachment` at `cursor` (or replaces `range`), adding spaces only where needed. */
export function insertAttachmentMention(
  prompt: Prompt,
  cursor: number,
  attachment: ImageAttachmentPart | PathAttachmentPart,
  range?: { start: number; end: number },
) {
  const inline = prompt.filter((part): part is InlinePart => !isAttachment(part))
  const attachments = prompt.filter(isAttachment)
  const existingMentions = inline.filter((part): part is AttachmentMentionPart => part.type === "attachment")
  const label = attachmentMentionLabels(attachments, existingMentions).get(attachment.id) ?? attachment.filename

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
  const startPos = Math.max(0, Math.min(range?.start ?? cursor, text.length))
  const endPos = Math.max(startPos, Math.min(range?.end ?? cursor, text.length))
  const beforeChar = startPos > 0 ? text[startPos - 1] : undefined
  const afterChar = endPos < text.length ? text[endPos] : undefined
  const leadingSpace = beforeChar !== undefined && !/\s/.test(beforeChar)
  const trailingSpace = afterChar === undefined || !/\s/.test(afterChar)

  const inserted: InlinePart[] = [
    ...(leadingSpace ? [{ type: "text" as const, content: " ", start: 0, end: 0 }] : []),
    mention,
    ...(trailingSpace ? [{ type: "text" as const, content: " ", start: 0, end: 0 }] : []),
  ]

  let offset = 0
  let placed = false

  const nextInline = inline.flatMap<InlinePart>((part) => {
    const partStart = offset
    const partEnd = partStart + part.content.length
    offset = partEnd

    if (placed) return partEnd <= endPos ? [] : [part]

    if (part.type === "text" && startPos >= partStart && endPos <= partEnd) {
      placed = true
      const before = part.content.slice(0, startPos - partStart)
      const after = part.content.slice(endPos - partStart)

      return [
        ...(before ? [{ type: "text" as const, content: before, start: 0, end: 0 }] : []),
        ...inserted,
        ...(after ? [{ type: "text" as const, content: after, start: 0, end: 0 }] : []),
      ]
    }

    if (startPos > partStart) return [part]
    placed = true

    return [...inserted, part]
  })

  if (!placed) nextInline.push(...inserted)

  const normalized = withOffsets(mergeAdjacentText([...nextInline, ...attachments]))
  const stepSpace = trailingSpace || afterChar === " " || afterChar === "\t"
  // Step past an existing space/tab (never a newline) so typing right after inserting does not abut the pill.
  const nextCursor = startPos + (leadingSpace ? 1 : 0) + mention.content.length + (stepSpace ? 1 : 0)

  return { prompt: normalized, cursor: nextCursor }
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

const SIZE_UNITS = ["kilobyte", "megabyte", "gigabyte"] as const

/** An attachment's size the way file managers show it: decimal units from kilobytes up, with one decimal place. */
export function formatAttachmentSize(bytes: number, locale: string) {
  let value = bytes / 1000
  let unit = 0

  // 999.95 would round up to 1000.0 in the smaller unit.
  while (value >= 999.95 && unit < SIZE_UNITS.length - 1) {
    value /= 1000
    unit++
  }

  return new Intl.NumberFormat(locale, {
    style: "unit",
    unit: SIZE_UNITS[unit],
    unitDisplay: "short",
    minimumFractionDigits: 1,
    maximumFractionDigits: 1,
  }).format(value)
}
