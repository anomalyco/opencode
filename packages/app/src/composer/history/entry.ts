import type { Prompt } from "@/composer/state"
import type { SelectedLineRange } from "@/workspaces/files/model"
import { clonePrompt, isAttachment } from "../prompt-parts"
import type { PromptHistoryComment, PromptHistoryEntry } from "../schema"

export type { PromptHistoryComment, PromptHistoryEntry } from "../schema"

// Attachments keep their bytes pinned for as long as history references them, so only the most
// recent entries may carry them; older entries are kept only when they are attachment-free.
const MAX_RECENT_HISTORY = 100

// Per session, so one busy session cannot push out every other session's entries.
const MAX_SESSION_HISTORY = 50

const MAX_HISTORY = 200

export type PromptHistoryStoredEntry = PromptHistoryEntry

/**
 * The entries a composer recalls: one session's, or every session's without `sessionID`. A prompt repeated in a row,
 * whichever sessions it was sent to, is recalled once.
 */
export function sessionHistoryEntries(entries: PromptHistoryStoredEntry[], sessionID: string | undefined) {
  const recalled = sessionID === undefined ? entries : entries.filter((entry) => entry.sessionID === sessionID)

  return recalled.filter((entry, index) => index === 0 || !isPromptEqual(recalled[index - 1], entry))
}

function cloneSelection(selection: SelectedLineRange): SelectedLineRange {
  const result: SelectedLineRange = {
    start: selection.start,
    end: selection.end,
  }

  if (selection.side) result.side = selection.side

  if (selection.endSide) result.endSide = selection.endSide

  return result
}

export function clonePromptHistoryComments(comments: PromptHistoryComment[]) {
  return comments.map((comment) => ({
    ...comment,
    selection: cloneSelection(comment.selection),
  }))
}

export function prependHistoryEntry(
  entries: PromptHistoryStoredEntry[],
  prompt: Prompt,
  comments: PromptHistoryComment[],
  sessionID: string,
) {
  const text = prompt
    .map((part) => ("content" in part ? part.content : ""))
    .join("")
    .trim()

  const hasAttachments = prompt.some(isAttachment)
  const hasComments = comments.some((comment) => !!comment.comment.trim())

  if (!text && !hasAttachments && !hasComments) return entries

  const entry = {
    prompt: clonePrompt(prompt),
    comments: clonePromptHistoryComments(comments),
    sessionID,
  } satisfies PromptHistoryEntry

  // Compared with the newest entry of any session, so recall across sessions keeps the order prompts were sent in.
  const last = entries[0]

  if (last && last.sessionID === sessionID && isPromptEqual(last, entry)) return entries
  const counts = new Map<string, number>()

  return [entry, ...entries]
    .filter((item) => {
      // An entry without a session shares no limit; the total limit ages it out.
      if (item.sessionID === undefined) return true
      const count = (counts.get(item.sessionID) ?? 0) + 1
      counts.set(item.sessionID, count)

      return count <= MAX_SESSION_HISTORY
    })
    .filter((item, index) => index < MAX_RECENT_HISTORY || !item.prompt.some(isAttachment))
    .slice(0, MAX_HISTORY)
}

// A send that failed puts its prompt back in the composer, so the entry recorded for it would
// only duplicate the draft and keep its attachments referenced for as long as history holds it.
export function removeHistoryEntry(
  entries: PromptHistoryStoredEntry[],
  prompt: Prompt,
  comments: PromptHistoryComment[],
  sessionID: string,
) {
  const entry = { prompt, comments } satisfies PromptHistoryEntry
  const next = entries.filter((item) => item.sessionID !== sessionID || !isPromptEqual(item, entry))

  return next.length === entries.length ? entries : next
}

function isCommentEqual(commentA: PromptHistoryComment, commentB: PromptHistoryComment) {
  return (
    commentA.path === commentB.path &&
    commentA.comment === commentB.comment &&
    commentA.origin === commentB.origin &&
    commentA.preview === commentB.preview &&
    commentA.selection.start === commentB.selection.start &&
    commentA.selection.end === commentB.selection.end &&
    commentA.selection.side === commentB.selection.side &&
    commentA.selection.endSide === commentB.selection.endSide
  )
}

function isPromptEqual(entryA: PromptHistoryStoredEntry, entryB: PromptHistoryStoredEntry) {
  if (entryA.prompt.length !== entryB.prompt.length) return false

  for (let i = 0; i < entryA.prompt.length; i++) {
    const partA = entryA.prompt[i]
    const partB = entryB.prompt[i]

    if (partA.type !== partB.type) return false

    if (partA.type === "text" && partA.content !== (partB.type === "text" ? partB.content : "")) return false

    if (partA.type === "session" && (partB.type !== "session" || partA.id !== partB.id)) return false

    if (partA.type === "file") {
      if (partA.path !== (partB.type === "file" ? partB.path : "")) return false
      const a = partA.selection
      const b = partB.type === "file" ? partB.selection : undefined

      const sameSelection =
        (!a && !b) ||
        (!!a &&
          !!b &&
          a.startLine === b.startLine &&
          a.startChar === b.startChar &&
          a.endLine === b.endLine &&
          a.endChar === b.endChar)

      if (!sameSelection) return false
    }

    if (partA.type === "agent" && partA.name !== (partB.type === "agent" ? partB.name : "")) return false

    if (partA.type === "skill") {
      if (partB.type !== "skill" || partA.id !== partB.id || partA.name !== partB.name) return false
    }

    if (isAttachment(partA) && partA.id !== (isAttachment(partB) ? partB.id : "")) return false
  }

  if (entryA.comments.length !== entryB.comments.length) return false

  for (let i = 0; i < entryA.comments.length; i++) {
    const commentA = entryA.comments[i]
    const commentB = entryB.comments[i]

    if (!commentA || !commentB || !isCommentEqual(commentA, commentB)) return false
  }

  return true
}
