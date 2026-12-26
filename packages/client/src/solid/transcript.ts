// Pure helpers over one session's transcript: an array of messages and the index from message ID to position.
// They read or change the draft they are given and never touch the store themselves.

import type { SessionMessageInfo, ToolContent } from "../promise"

export type Transcript = SessionMessageInfo[]
export type TranscriptIndex = Map<string, number>

export function append(messages: Transcript, index: TranscriptIndex, item: SessionMessageInfo) {
  if (index.has(item.id)) return
  index.set(item.id, messages.length)
  messages.push(item)
}

export function activeAssistant(messages: Transcript) {
  const item = messages.findLast((item) => item.type === "assistant" && !item.time.completed)
  return item?.type === "assistant" ? item : undefined
}

export function latestAssistant(messages: Transcript) {
  const item = messages.findLast((item) => item.type === "assistant")
  return item?.type === "assistant" ? item : undefined
}

export function shell(messages: Transcript, shellID: string) {
  const item = messages.findLast((item) => item.type === "shell" && item.shellID === shellID)
  return item?.type === "shell" ? item : undefined
}

export function compaction(messages: Transcript) {
  const item = messages.findLast((item) => item.type === "compaction" && item.status === "running")
  return item?.type === "compaction" ? item : undefined
}

export function reindex(messages: Transcript, index: TranscriptIndex, start: number) {
  for (let position = start; position < messages.length; position++) {
    const item = messages[position]
    if (item) index.set(item.id, position)
  }
}

// Keeps an empty `data:<mime>;base64,` URI so the item still says what it was. It is built from `mime` because any
// slice of the original URI is a V8 sliced string that keeps the whole payload alive.
export function omitFileData(content: [ToolContent, ...ToolContent[]]): [ToolContent, ...ToolContent[]] {
  const omit = (item: ToolContent): ToolContent =>
    item.type === "file" && item.uri.startsWith("data:") ? { ...item, uri: `data:${item.mime};base64,` } : item
  return [omit(content[0]), ...content.slice(1).map(omit)]
}
