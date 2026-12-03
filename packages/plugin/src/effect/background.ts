import type { Session } from "@opencode/schema/session"
import type { Effect } from "effect"

/** An active background task, as `SessionIdle.background` reports it to the `experimental.idle` hook. */
export interface BackgroundTaskInfo {
  readonly id: string
  readonly sessionID: Session.ID
  readonly description: string
}

/** A plugin's handle to one active task. Settling is idempotent and removes it from the active list. */
export interface BackgroundTask {
  readonly id: string
  readonly complete: Effect.Effect<void>
  readonly fail: (error?: unknown) => Effect.Effect<void>
  readonly cancel: Effect.Effect<void>
}

export interface BackgroundRegisterInput {
  readonly sessionID: Session.ID
  readonly description: string
  /** Unique per plugin. Reusing an active id fails instead of replacing the running task. */
  readonly id?: string
}

/**
 * Background work a plugin runs outside the Session, such as a remote benchmark. While a task is
 * active it is listed in `SessionIdle.background` and `/goal` waits for it instead of continuing.
 *
 * Registering a task does not wake the Session. When the work finishes, settle the task and send a
 * synthetic message so the Session can run again. Without a wake-up, `/goal` pauses after its wait
 * limit instead of waiting forever.
 *
 * The task belongs to the plugin scope: unloading the plugin removes it. Task state is process-local,
 * so a server restart drops it.
 */
export interface BackgroundDomain {
  readonly register: (input: BackgroundRegisterInput) => Effect.Effect<BackgroundTask, Error>
}
