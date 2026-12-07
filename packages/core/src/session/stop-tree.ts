export * as SessionStopTree from "./stop-tree.js"

import { Effect } from "effect"
import { SessionStopping } from "./stopping.js"
import type { Job } from "../job.js"
import type { Session } from "../session.js"
import type { SessionInbox } from "./inbox.js"
import type { SessionSchema } from "./schema.js"

/**
 * `resume` marks a stop the caller intends to continue from: the walk leaves the Session's own queued user input
 * pending so the caller can resume it, and drops only the notices that would ring back into it.
 */
export type StopOptions = { readonly resume?: boolean }

const ChildLimit = 1000

/** Pending inbox notices: the settlements a stopped tree reported into this Session. */
const notices = (items: ReadonlyArray<SessionInbox.Info>) => items.filter((item) => item.type === "synthetic")

export const make = (sessions: Session.Interface, jobs: Job.Interface) => {
  /** Drops pending inbox items, or only the notices, so a resumed stop keeps what the user typed. */
  const cancelPendingInbox = (sessionID: SessionSchema.ID, onlyNotices?: boolean) =>
    Effect.gen(function* () {
      const pending = yield* sessions.inbox(sessionID).pipe(Effect.orElseSucceed(() => []))
      const items = onlyNotices ? notices(pending) : pending
      yield* Effect.forEach(
        items,
        (item) => sessions.cancelInbox({ sessionID, inboxID: item.id }).pipe(Effect.ignore),
        { discard: true },
      )
    })

  // Stops and joins everything a Session owns: its queued notices, background jobs, active execution, and any
  // descendants. Marks the tree stopping before cancelling jobs so no late settlement reports to a Session someone
  // stopped, and cancels jobs quietly so a notifier that runs after the marks are gone still sends nothing.
  //
  // Every node holds its mark in an `ensuring`, so a walk interrupted partway — a client hanging up on a stop
  // request, or a descendant's stop failing — never leaves a Session marked stopping for the rest of the process's
  // life, which would silently drop every report it later starts.
  //
  // A node releases its mark once its own execution has settled and before any successor work: the mark gates
  // reports, not new work, and holding it across a resumed turn would drop the reports of subagents that turn starts.
  const stopNode = (sessionID: SessionSchema.ID, resume: boolean): Effect.Effect<boolean> =>
    Effect.gen(function* () {
      SessionStopping.markStopping(sessionID)
      const stoppedChildren = new Set<SessionSchema.ID>()
      let stopped = false
      return yield* Effect.gen(function* () {
        while (true) {
          yield* cancelPendingInbox(sessionID, resume)
          const known = (yield* sessions.list({ parentID: sessionID, limit: ChildLimit }).pipe(Effect.orDie)).data
          for (const item of known) SessionStopping.markStopping(item.id)
          yield* Effect.gen(function* () {
            yield* jobs.cancelSession(sessionID, { quiet: true })
            // This walk owns the cascade, so the Session's own interrupt only stops this node.
            if (yield* sessions.interrupt(sessionID, { cascade: false })) stopped = true
            yield* sessions.wait(sessionID).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
            yield* jobs.cancelSession(sessionID, { quiet: true })
            const children = (yield* sessions.list({ parentID: sessionID, limit: ChildLimit }).pipe(Effect.orDie)).data
            for (const item of children) {
              stoppedChildren.add(item.id)
              // A stopped descendant counts too: the caller is asking whether anything in the tree was interrupted,
              // not only whether this node had a turn in flight.
              if (yield* stopNode(item.id, false)) stopped = true
            }
          }).pipe(
            Effect.ensuring(
              Effect.sync(() => {
                for (const item of known) SessionStopping.unmarkStopping(item.id)
              }),
            ),
          )
          // Quiescent once nothing a stopped tree could report is pending and nothing new appeared: notices only, so
          // a resumed stop's own queued input doesn't keep the loop spinning.
          const remaining = notices(yield* sessions.inbox(sessionID).pipe(Effect.orElseSucceed(() => [])))
          const stillActive = (yield* sessions.active).has(sessionID)
          const next = (yield* sessions.list({ parentID: sessionID, limit: ChildLimit }).pipe(Effect.orDie)).data
          const hasNewChild = next.some((item) => !stoppedChildren.has(item.id))
          if (remaining.length === 0 && !stillActive && !hasNewChild) return stopped
        }
      }).pipe(Effect.ensuring(Effect.sync(() => SessionStopping.unmarkStopping(sessionID))))
    })

  return {
    cancelPendingInbox,
    /** Stops `sessionID` and its tree; resolves once the tree has settled. Returns whether anything was interrupted. */
    stopTree: (sessionID: SessionSchema.ID, options?: StopOptions) => stopNode(sessionID, options?.resume === true),
  }
}
