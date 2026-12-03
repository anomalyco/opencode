export * as SessionInterruptTree from "./interrupt-tree.js"

import { Effect } from "effect"
import type { Job } from "../../job.js"
import type { SessionExecution } from "../execution.js"
import type { SessionSchema } from "../schema.js"
import type { SessionStore } from "../store.js"
import { SessionStopping } from "../stopping.js"

/** Children read per node. The walk itself is unbounded; `seen` is what keeps it finite. */
const ChildLimit = 1000

/** The services a tree stop needs. `session.ts` supplies them from its own layer. */
export interface Deps {
  readonly store: Pick<SessionStore.Interface, "list">
  readonly jobs: Pick<Job.Interface, "cancelSession">
  /**
   * Interrupts one Session. Must not cascade — this walk owns the cascade, so it takes the plain per-Session
   * interrupt (`Session.Handle.interrupt`).
   */
  readonly interrupt: SessionExecution.Interface["interrupt"]
  readonly awaitIdle: SessionExecution.Interface["awaitIdle"]
}

/**
 * Stops a Session and everything it started, top down.
 *
 * Each node: cancel its jobs, interrupt it, cancel again for anything its last step started, then recurse into its
 * children. Cancelling instead of completing is what matters — a cancelled job sends no completion notice, so
 * nothing wakes a Session the user stopped.
 *
 * A node is marked stopping before it is interrupted and stays marked until it settles. That is the whole point of
 * doing the tree in one place: an interrupted child's report is dropped instead of being admitted, so no doorbell
 * is rung against a Session whose execution is already being torn down — and a wake that survives interruption
 * cleanup starts a fresh execution, which is what made a stopped session keep issuing tool calls.
 *
 * Returns whether the root's execution was interrupted, and resolves once every node in the tree has settled.
 */
export const stop = (deps: Deps) =>
  Effect.fn("SessionInterruptTree.stop")(function* (
    rootID: SessionSchema.ID,
    options?: { readonly resume?: boolean },
  ) {
    const seen = new Set<SessionSchema.ID>()

    const walk = (
      sessionID: SessionSchema.ID,
      options?: { readonly resume?: boolean },
    ): Effect.Effect<boolean> =>
      Effect.gen(function* () {
        if (seen.has(sessionID)) return false
        seen.add(sessionID)

        // `options` only reaches the root: children are stopped outright, never re-steered.
        SessionStopping.markStopping(sessionID)
        yield* deps.jobs.cancelSession(sessionID)
        const interrupted = yield* deps.interrupt(sessionID, options)
        yield* deps.jobs.cancelSession(sessionID)

        const children = yield* deps.store.list({ parentID: sessionID, limit: ChildLimit })
        yield* Effect.forEach(children, (child) => walk(child.id), { concurrency: 1, discard: true })

        yield* deps.awaitIdle(sessionID)
        SessionStopping.unmarkStopping(sessionID)
        return interrupted
      })

    return yield* walk(rootID, options)
  })
