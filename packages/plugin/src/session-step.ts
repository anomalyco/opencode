import type { Agent } from "@opencode/schema/agent"
import type { Model } from "@opencode/schema/model"
import type { Session } from "@opencode/schema/session"
import type { SessionMessage } from "@opencode/schema/session-message"
import type { Schema } from "effect"

/**
 * Experimental. Prepare hidden context for an already scheduled primary model step.
 * The host replays contributions with the assistant message, never through the inbox.
 * Treat this as a pure preparation hook: a new window or recovery before commit can prepare again.
 */
export interface SessionStep {
  readonly sessionID: Session.ID
  readonly parentID?: Session.ID
  readonly agent: Agent.ID
  readonly model: Model.Ref
  /** A steer continues the active turn. Timestamps are Unix milliseconds. */
  readonly turn: {
    readonly id: string
    readonly started: number
    /** Small JSON values carried across steps and compaction. Key by plugin ID. */
    readonly state: Record<string, Schema.Json>
  }
  readonly step: { readonly id: SessionMessage.ID; readonly started: number }
  /** The checkpoint at the start of this context window, absent before compaction. */
  readonly compactionID?: SessionMessage.ID
  /** Append trusted instructions as system, ordinary context as synthetic. Neither schedules another step. */
  readonly messages: Array<Pick<SessionMessage.System | SessionMessage.Synthetic, "type" | "text">>
}
