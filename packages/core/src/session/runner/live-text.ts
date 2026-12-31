export * as LiveText from "./live-text.js"

import type { SessionMessage } from "../message.js"

/**
 * Text streamed so far for the open text part of locally running assistant messages, keyed by
 * assistant message id. Deltas are only published as ephemeral events, so message reads overlay
 * it onto the running text part; this keeps clients that load a session mid-stream from seeing
 * an empty part.
 */
const live = new Map<string, string>()

export function set(messageID: string, text: string) {
  live.set(messageID, text)
}

export function append(messageID: string, delta: string) {
  const text = live.get(messageID)
  if (text === undefined) return
  live.set(messageID, text + delta)
}

export const get = (messageID: string) => live.get(messageID)

export function clear(messageID: string) {
  live.delete(messageID)
}

export function overlay(message: SessionMessage.Info): SessionMessage.Info
export function overlay(message: SessionMessage.MediaInfo): SessionMessage.MediaInfo
export function overlay(message: SessionMessage.Info | SessionMessage.MediaInfo) {
  if (message.type !== "assistant") return message
  const text = live.get(message.id)
  if (text === undefined) return message
  const index = message.content.findLastIndex((part) => part.type === "text")
  if (index === -1) return message
  return {
    ...message,
    content: message.content.map((part, position) =>
      position === index && part.type === "text" ? { ...part, text } : part,
    ),
  }
}
