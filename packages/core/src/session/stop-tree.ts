export * as SessionStopTree from "./stop-tree.js"

import { Effect } from "effect"
import { CodeModeAgents } from "../codemode/agents.js"
import type { Job } from "../job.js"
import type { NotFoundError } from "./error.js"
import type { SessionMessage } from "./message.js"
import type { SessionSchema } from "./schema.js"

export type Sessions = {
  readonly inbox: (
    sessionID: SessionSchema.ID,
  ) => Effect.Effect<ReadonlyArray<{ readonly id: SessionMessage.ID }>, unknown>
  readonly cancelInbox: (input: {
    readonly sessionID: SessionSchema.ID
    readonly inboxID: SessionMessage.ID
  }) => Effect.Effect<void, unknown>
  readonly list: (input: {
    readonly parentID: SessionSchema.ID
    readonly limit: number
  }) => Effect.Effect<{ readonly data: ReadonlyArray<{ readonly id: SessionSchema.ID }> }, unknown>
  readonly interrupt: (sessionID: SessionSchema.ID) => Effect.Effect<unknown>
  readonly wait: (sessionID: SessionSchema.ID) => Effect.Effect<void, NotFoundError>
  readonly active: Effect.Effect<ReadonlySet<SessionSchema.ID>>
}

export const make = (sessions: Sessions, jobs: Job.Interface) => {
  const cancelPendingInbox = (sessionID: SessionSchema.ID) =>
    Effect.gen(function* () {
      const pending = yield* sessions.inbox(sessionID).pipe(Effect.orElseSucceed(() => []))
      yield* Effect.forEach(
        pending,
        (item) => sessions.cancelInbox({ sessionID, inboxID: item.id }).pipe(Effect.ignore),
        { discard: true },
      )
    })

  // Stops and joins everything a worker owns: queued inbox items, background jobs, its active execution, and any
  // descendants. Marks children stopping before cancelling their jobs so no late settlement reports to a parent, and
  // cancels jobs quietly so a notifier that runs after the marks are gone still sends nothing.
  const stopTree = (sessionID: SessionSchema.ID): Effect.Effect<void> =>
    Effect.gen(function* () {
      CodeModeAgents.markStopping(sessionID)
      return yield* Effect.gen(function* () {
        const stoppedChildren = new Set<SessionSchema.ID>()
        while (true) {
          yield* cancelPendingInbox(sessionID)
          const knownChildren = yield* sessions.list({ parentID: sessionID, limit: 1000 }).pipe(Effect.orDie)
          for (const item of knownChildren.data) CodeModeAgents.markStopping(item.id)
          yield* Effect.gen(function* () {
            yield* jobs.cancelSession(sessionID, { quiet: true })
            yield* sessions.interrupt(sessionID)
            yield* sessions.wait(sessionID).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
            yield* jobs.cancelSession(sessionID, { quiet: true })
            const children = yield* sessions.list({ parentID: sessionID, limit: 1000 }).pipe(Effect.orDie)
            for (const item of children.data) {
              stoppedChildren.add(item.id)
              yield* stopTree(item.id)
            }
          }).pipe(
            Effect.ensuring(
              Effect.sync(() => {
                for (const item of knownChildren.data) CodeModeAgents.unmarkStopping(item.id)
              }),
            ),
          )
          const remainingInbox = yield* sessions.inbox(sessionID).pipe(Effect.orElseSucceed(() => []))
          const stillActive = (yield* sessions.active).has(sessionID)
          const nextChildren = yield* sessions.list({ parentID: sessionID, limit: 1000 }).pipe(Effect.orDie)
          const hasNewChild = nextChildren.data.some((item) => !stoppedChildren.has(item.id))
          if (remainingInbox.length === 0 && !stillActive && !hasNewChild) return
        }
      }).pipe(Effect.ensuring(Effect.sync(() => CodeModeAgents.unmarkStopping(sessionID))))
    })

  return { cancelPendingInbox, stopTree }
}
