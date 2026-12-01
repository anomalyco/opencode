import type { SessionMessageInfo, SessionMessageUser } from "@opencode/client/promise"
import { MessageOrigin } from "@opencode/schema/message-origin"

export function selectSessionUserMessages(messages: SessionMessageInfo[]) {
  return messages.filter((message): message is SessionMessageUser => message.type === "user")
}

/**
 * Whether a user message belongs to the user's own composer and may be restored into it on undo, rewind, withdraw or
 * recall. Incoming prompts from automations, other sessions or external sources are never restored into the composer.
 */
export function isRestorablePrompt(message: Pick<SessionMessageUser, "metadata">): boolean {
  const origin = MessageOrigin.read(message.metadata)

  return origin === undefined || origin.type === "voice"
}

/**
 * The latest prompt, unless the model has already answered it with text or a tool call, or something else has run
 * since: a shell command, a compaction and a synthetic prompt each start a run of their own. Incoming prompts from
 * automations, other sessions or external sources are never restored into the user's composer.
 */
export function selectUnansweredPrompt(messages: SessionMessageInfo[]) {
  const index = messages.findLastIndex((message) => message.type === "user")
  const message = messages[index]

  if (message?.type !== "user" || !isRestorablePrompt(message)) return

  const answered = messages.slice(index + 1).some((item) => {
    if (item.type === "shell" || item.type === "compaction" || item.type === "synthetic") return true

    return (
      item.type === "assistant" &&
      item.content.some((part) => part.type === "tool" || (part.type === "text" && part.text.trim() !== ""))
    )
  })

  return answered ? undefined : message
}

export function selectVisibleSessionUserMessages(messages: SessionMessageUser[], revertMessageID?: string) {
  if (!revertMessageID) return messages

  return messages.filter((message) => message.id < revertMessageID)
}
