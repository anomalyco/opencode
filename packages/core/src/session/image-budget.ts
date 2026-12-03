export * as SessionImageBudget from "./image-budget.js"

import type { Message } from "@opencode/ai/effect"
import type { SessionMessage } from "./message.js"

/** The selected checkpoint, not necessarily the newest checkpoint stored in the Session. */
export interface History {
  readonly epoch: string
  readonly origins: ReadonlyMap<string, Origin>
}

export interface Origin {
  readonly messageID: SessionMessage.ID
  /** Native-window messages belong to their checkpoint; their embedded IDs survive forks unchanged. */
  readonly key: string
}

export const epoch = (messages: ReadonlyArray<SessionMessage.Info>) => {
  const first = messages[0]
  return first?.type === "compaction" && first.status === "completed" ? first.id : ""
}

export const locator = (message: Message, toolCallID?: string) =>
  message.id === undefined ? undefined : JSON.stringify([message.id, toolCallID ?? null])

export const key = (origin: Origin, fingerprint: string) => JSON.stringify([origin.key, fingerprint])
