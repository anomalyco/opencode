export * as SessionStopTree from "./stop-tree.js"

import { Effect } from "effect"
import { SessionStopping } from "./stopping.js"
import type { Job } from "../job.js"
import type { Session } from "../session.js"
import type { SessionInbox } from "./inbox.js"
import type { SessionSchema } from "./schema.js"

/**
 * How a stop treats the Session's pending inbox. An ordinary interrupt drops only the notices a stopped tree reported
 * into it, so whatever the user queued survives to be resumed or sent later; `all` also drops their own prompts, which
 * only makes sense for a stop that closes the Session outright — Code Mode worker teardown and `cancel`.
 */
export type StopOptions = { readonly pending?: "notices" | "all" }

const ChildLimit = 1000

/** Pending inbox notices: the settlements a stopped tree reported into this Session. */
const notices = (items: ReadonlyArray<SessionInbox.Info>) => items.filter((item) => item.type === "synthetic")

export const make = (sessions: Session.Interface, jobs: Job.Interface) => {
  const cancelItems = (sessionID: SessionSchema.ID, items: ReadonlyArray<SessionInbox.Info>) =>
    Effect.forEach(
      items,
      (item) => sessions.cancelInbox({ sessionID, inboxID: item.id }).pipe(Effect.ignore),
      { discard: true },
    )

  /** Drops every pending inbox item. Only for a stop that closes the Session outright. */
  const cancelPendingInbox = (sessionID: SessionSchema.ID) =>
    Effect.gen(function* () {
      yield* cancelItems(sessionID, yield* sessions.inbox(sessionID).pipe(Effect.orElseSucceed(() => [])))
    })

  /** Drops the notices a stopped tree reported into the Session, leaving the user's own queued input pending. */
  const cancelNotices = (sessionID: SessionSchema.ID) =>
    Effect.gen(function* () {
      yield* cancelItems(sessionID, notices(yield* sessions.inbox(sessionID).pipe(Effect.orElseSucceed(() => []))))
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
  const stopNode = (sessionID: SessionSchema.ID, dropAll: boolean): Effect.Effect<boolean> =>
    Effect.gen(function* () {
      SessionStopping.markStopping(sessionID)
      const stoppedChildren = new Set<SessionSchema.ID>()
      let stopped = false
      return yield* Effect.gen(function* () {
        while (true) {
          yield* dropAll ? cancelPendingInbox(sessionID) : cancelNotices(sessionID)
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
              if (yield* stopNode(item.id, dropAll)) stopped = true
            }
          }).pipe(
            Effect.ensuring(
              Effect.sync(() => {
                for (const item of known) SessionStopping.unmarkStopping(item.id)
              }),
            ),
          )
          // Quiescent once nothing a stopped tree could report is pending and nothing new appeared. Notices only: a
          // queued prompt the user meant to keep would otherwise keep the loop spinning forever.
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
    stopTree: (sessionID: SessionSchema.ID, options?: StopOptions) =>
      stopNode(sessionID, options?.pending === "all"),
  }
}
