import type { OpenCodeEvent } from "@opencode/client/effect"
import type { Session } from "@opencode/schema/session"
import { Cause, Effect } from "effect"
import type { ACPConnection } from "./connection"

export const UpdateMethod = "opencode/session/turn_update"

/** Whether the root session is at work, reported to the client only while none of its prompts is open. */
export type Activity = {
  readonly sessionID: Session.ID
  working: boolean
  prompts: number
  reported: boolean
}

type End = {
  readonly status: "completed" | "interrupted" | "failed"
  readonly error?: { readonly type: string; readonly message: string }
}

export function make(sessionID: Session.ID): Activity {
  return { sessionID, working: false, prompts: 0, reported: false }
}

/** Applies `change` and reports the transition that it causes, if any. */
export const update = (
  connection: ACPConnection.Interface,
  activity: Activity,
  change: Partial<Pick<Activity, "working" | "prompts">>,
  end: End = { status: "completed" },
) =>
  Effect.suspend(() => {
    Object.assign(activity, change)
    const running = activity.working && activity.prompts === 0
    if (running === activity.reported) return Effect.void
    activity.reported = running
    return connection
      .extNotification(UpdateMethod, { sessionId: activity.sessionID, ...(running ? { status: "running" } : end) })
      .pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause) ? Effect.void : Effect.logWarning("ACP turn update failed", cause),
        ),
      )
  })

export const observe = (connection: ACPConnection.Interface, activity: Activity, event: OpenCodeEvent) => {
  switch (event.type) {
    case "session.execution.started":
    case "session.execution.succeeded":
    case "session.execution.interrupted":
    case "session.execution.failed":
      if (event.data.sessionID !== activity.sessionID) return Effect.void
      return update(connection, activity, { working: event.type === "session.execution.started" }, end(event))
    default:
      return Effect.void
  }
}

function end(event: OpenCodeEvent): End {
  if (event.type === "session.execution.interrupted") return { status: "interrupted" }
  if (event.type !== "session.execution.failed") return { status: "completed" }
  return { status: "failed", error: { type: event.data.error.type, message: event.data.error.message } }
}

export * as ACPActivity from "./activity"
