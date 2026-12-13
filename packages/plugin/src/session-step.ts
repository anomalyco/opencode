import type { Model } from "@opencode/schema/model"
import type { Session } from "@opencode/schema/session"
import type { Schema } from "effect"

export interface SessionStepItem {
  /** A stable, plugin-qualified name. */
  readonly key: string
  readonly text: string
  /** Stored with the assistant, never sent to the model. */
  readonly metadata?: Record<string, Schema.Json>
}

/** Runs after input delivery, before a primary model request. Same-model retries replay the original text. */
export interface SessionStep {
  readonly sessionID: Session.ID
  readonly parentID?: Session.ID
  readonly model: Model.Ref
  /** New work entering from idle or the queue, not an in-flight steer. */
  readonly wake: boolean
  /** Latest contribution for this model and key. Set compacted to also search behind the current window. */
  readonly previous: (
    key: string,
    options?: { compacted?: boolean },
  ) => Promise<{ item: SessionStepItem; visible: boolean } | undefined>
  /** Appended after input and replayed before this assistant. Only text reaches the model. */
  readonly system: Array<SessionStepItem>
}
