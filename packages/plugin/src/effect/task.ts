import type { Agent } from "@opencode/schema/agent"
import type { Session } from "@opencode/schema/session"
import type { SessionMessage } from "@opencode/schema/session-message"
import type { Hooks } from "./registration.js"

/**
 * A task row as the ledger stores it. Structurally typed here because the ledger's schema lives in
 * core; core's Task.Info is assignable to it.
 */
export interface TaskRecord {
  readonly id: string
  readonly projectID: string
  readonly sessionID?: string
  readonly subject: string
  readonly description?: string
  readonly status: "pending" | "in_progress" | "completed"
  readonly owner?: string
  readonly activeForm?: string
  readonly metadata?: Readonly<Record<string, unknown>>
  /** Open blockers only — tasks that must complete before this one can start. */
  readonly blockedBy: readonly string[]
  /** Tasks waiting on this one to complete. */
  readonly blocks: readonly string[]
  readonly time: { readonly created: number; readonly updated: number }
}

/** One task-lifecycle event: the task as saved, plus the session context that produced it. */
export interface TaskEvent {
  readonly task: TaskRecord
  readonly sessionID: Session.ID
  readonly agent: Agent.ID
  readonly messageID: SessionMessage.ID
}

export interface TaskHooks {
  /** A task was created in the project's shared ledger. */
  readonly created: TaskEvent
  /** A task's status became "completed", whether on creation or on update. */
  readonly completed: TaskEvent
}

export interface TaskDomain {
  readonly hook: Hooks<TaskHooks>
}