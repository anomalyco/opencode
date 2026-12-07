import type { SessionMessageUser } from "@opencode/client/promise"
import { Option, Schema } from "effect"
import { Persistence } from "@/runtime/persistence/schema"
import { getFilename } from "@opencode/util/path"
import { uuid } from "@opencode/util/uuid"
import { FileSelection } from "@/workspaces/files/types"
import { durableNote, LegacyBrowserNote, NoteComment, QuoteComment, type ContextItem } from "./schema"

const PromptFileComment = Persistence.struct({
  type: Schema.optional(Schema.Literal("file")),
  path: Schema.String,
  selection: Persistence.optional(FileSelection),
  comment: Schema.String,
  preview: Persistence.optional(Schema.String),
  origin: Persistence.optional(Schema.Literals(["review", "file"])),
})

type PromptFileComment = typeof PromptFileComment.Type

export type PromptComment = PromptFileComment | NoteComment | QuoteComment

const PromptAttachmentMention = Persistence.struct({
  start: Schema.Finite,
  end: Schema.Finite,
  text: Schema.String,
})

/** An attachment the model receives as a path on the server rather than inline bytes. */
export const PromptAttachmentReference = Persistence.struct({
  name: Schema.String,
  mime: Schema.String,
  path: Schema.String,
  mentions: Persistence.optional(Persistence.array(PromptAttachmentMention)),
})

export type PromptAttachmentReference = typeof PromptAttachmentReference.Type

// Presentation metadata needs a comments list, which prompts from other clients lack; a malformed comment or
// attachment is skipped rather than discarding the rest.
const decodePromptPresentation = Schema.decodeUnknownOption(
  Schema.Struct({
    displayText: Schema.String,
    comments: Schema.Array(Schema.Unknown),
    attachments: Persistence.array(PromptAttachmentReference),
  }),
)

const decodePromptComment = Schema.decodeUnknownOption(
  Schema.Union([NoteComment, QuoteComment, LegacyBrowserNote, PromptFileComment]),
)

export function readPromptPresentation(metadata: SessionMessageUser["metadata"]) {
  return Option.getOrUndefined(
    Option.map(decodePromptPresentation(metadata), (presentation) => ({
      displayText: presentation.displayText,
      attachments: presentation.attachments,
      comments: presentation.comments.flatMap((item): PromptComment[] => Option.toArray(decodePromptComment(item))),
    })),
  )
}

export function formatAttachmentReference(input: PromptAttachmentReference) {
  const label = input.mentions?.[0]?.text
  const name = label?.startsWith("@") ? label.slice(1) : label

  if (name && name !== input.path && name !== getFilename(input.path))
    return `Attached file (${label}): \`${input.path}\``

  return `Attached file: \`${input.path}\``
}

/** A note reads with its live subject while it stays in the app process that attached it. */
export function formatNoteComment(input: NoteComment) {
  if (!input.comment.trim()) return `The user referenced ${input.live?.subject ?? input.subject}.`

  return `The user made the following comment regarding ${input.live?.subject ?? input.subject}: ${input.comment}`
}

/** Each quoted line is prefixed, so quoted text cannot end the quote early and read as the user's own words. */
export function formatQuoteComment(input: QuoteComment) {
  return [
    ...(input.source ? [`From ${input.source.subject}:`] : []),
    ...input.text.split("\n").map((line) => (line ? `> ${line}` : ">")),
    ...(input.comment ? ["", input.comment] : []),
  ].join("\n")
}

/** Restores a sent comment to the composer, for example after a revert or fork. */
export function commentContextItem(comment: PromptComment): ContextItem {
  // The message may predate this app process, so a note's live references can no longer be trusted.
  if (comment.type === "note") return { ...durableNote(comment), commentID: uuid() }

  if (comment.type === "quote") return { ...comment, commentID: uuid() }

  return {
    type: "file",
    path: comment.path,
    selection: comment.selection,
    comment: comment.comment,
    preview: comment.preview,
    commentOrigin: comment.origin,
  }
}

export function formatCommentNote(input: { path: string; selection?: FileSelection; comment: string }) {
  const start = input.selection ? Math.min(input.selection.startLine, input.selection.endLine) : undefined
  const end = input.selection ? Math.max(input.selection.startLine, input.selection.endLine) : undefined
  const startVersion = versionName(input.selection?.side)
  const endVersion = versionName(input.selection?.endSide ?? input.selection?.side)

  const range =
    start === undefined || end === undefined
      ? "this file"
      : start === end
        ? `line ${start}${startVersion ? ` (${startVersion} version)` : ""}`
        : startVersion === endVersion
          ? `lines ${start} through ${end}${startVersion ? ` (${startVersion} version)` : ""}`
          : `lines ${start}${startVersion ? ` (${startVersion} version)` : ""} through ${end}${endVersion ? ` (${endVersion} version)` : ""}`

  return `The user made the following comment regarding ${range} of ${input.path}: ${input.comment}`
}

function versionName(side: FileSelection["side"]) {
  if (side === "deletions") return "old" as const

  if (side === "additions") return "new" as const

  return undefined
}

function commentSide(version: string | undefined) {
  if (version === "old") return "deletions" as const

  if (version === "new") return "additions" as const

  return undefined
}

function commentSelection(start: number, end: number, startVersion?: string, endVersion?: string): FileSelection {
  const side = commentSide(startVersion)
  const endSide = commentSide(endVersion)

  const selection: FileSelection = {
    startLine: start,
    endLine: end,
    startChar: 0,
    endChar: 0,
  }

  if (side) selection.side = side

  if (endSide && endSide !== side) selection.endSide = endSide

  return selection
}

export function parseCommentNote(text: string) {
  const match = text.match(/^The user made the following comment regarding (.*?) of (.+?): ([\s\S]+)$/)

  if (!match) return
  const range = match[1]
  const path = match[2]
  const comment = match[3]

  if (range === "this file") return { path, comment } satisfies PromptComment

  const line = range.match(/^line (\d+)(?: \((old|new) version\))?$/)

  if (line)
    return { path, selection: commentSelection(Number(line[1]), Number(line[1]), line[2]), comment } satisfies PromptComment

  const same = range.match(/^lines (\d+) through (\d+)(?: \((old|new) version\))?$/)

  if (same)
    return {
      path,
      selection: commentSelection(Number(same[1]), Number(same[2]), same[3]),
      comment,
    } satisfies PromptComment

  const mixed = range.match(/^lines (\d+) \((old|new) version\) through (\d+) \((old|new) version\)$/)

  if (mixed)
    return {
      path,
      selection: commentSelection(Number(mixed[1]), Number(mixed[3]), mixed[2], mixed[4]),
      comment,
    } satisfies PromptComment
}
