import { ServerHandoff } from "@opencode/core/codemode/handoff-signal"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Duration, Effect, Exit } from "effect"

/** Code Mode script saving takes part of the client's request budget, leaving the daemon one second. */
const PTY_TIMEOUT = Duration.seconds(1)

/**
 * The persistent PTY handoff endpoint's work: mark a Code Mode handoff in flight whether or not a daemon exists, run
 * the Code Mode hook, prepare the daemon's ticket, and answer. Concurrent requests share one run so a client retry does
 * not prepare a second ticket or save the scripts twice.
 */
export const makePersistentPtyHandoff = Effect.fn("PersistentPtyHandoff.make")(function* (input: {
  readonly pty: Pick<PersistentPty.Interface, "handoff">
  readonly handoff: ServerHandoff.Interface
  /**
   * Runs before the daemon ticket is prepared and even when there is no daemon, so Code Mode can save its scripts.
   * Returns whether it had scripts to save, which leaves the Code Mode save part of the client's request budget.
   */
  readonly prepare?: () => Effect.Effect<unknown>
  /**
   * Runs when the handoff fails after `prepare` may have saved scripts, cancelling those runs since no next server is
   * coming. Defaults to Code Mode's saved-script discard.
   */
  readonly discard?: () => Effect.Effect<void>
  /**
   * The daemon handoff's share of the client's request budget. Defaults to 1s when `prepare` reports scripts to save,
   * and to no cap otherwise so a slower restart with only terminals behaves as before. `null` disables the cap.
   */
  readonly timeout?: Duration.Input | null
}) {
  let invalidate: Effect.Effect<void> | undefined
  // A failed or abandoned handoff leaves no signal and no saved scripts behind, so a retry starts from nothing.
  const reset = Effect.uninterruptible(
    Effect.gen(function* () {
      // Clear the signal before cancelling saved scripts: a run released by that cancel settles as failed work
      // instead of treating the handoff as one the next server will take over.
      yield* Effect.sync(() => input.handoff.clear())
      yield* Effect.ignoreCause((input.discard ?? (() => CodeModeTool.discardSaved))())
      yield* Effect.suspend(() => invalidate ?? Effect.void)
    }),
  )
  const run = Effect.gen(function* () {
    // Whatever the PTY state, this server is handing its Code Mode scripts to the next one.
    yield* Effect.sync(() => input.handoff.begin())
    const preparedScripts = yield* (input.prepare ?? (() => CodeModeTool.suspendAll))()
    // Saving Code Mode scripts is what makes the client's budget tight; without that work the daemon may take as long
    // as it did before this signal existed.
    const timeout = input.timeout === undefined ? (preparedScripts === true ? PTY_TIMEOUT : null) : input.timeout
    const prepared = input.pty.handoff()
    const withinBudget =
      timeout === null
        ? prepared
        : prepared.pipe(
            Effect.timeoutOrElse({
              duration: timeout,
              orElse: () =>
                Effect.fail(
                  new PersistentPty.UnavailableError({ message: "process daemon handoff preparation timed out" }),
                ),
            }),
          )
    const handoff = yield* withinBudget
    return { handoff }
  }).pipe(
    // A failed or abandoned handoff must not leave scripts thinking the next server will take them.
    Effect.onExit((exit) => (Exit.isFailure(exit) ? reset : Effect.void)),
  )
  const [handoff, invalidated] = yield* Effect.cachedInvalidateWithTTL(run, ServerHandoff.TTL)
  invalidate = invalidated
  return {
    handoff,
    /** The client's fallback after a failed handoff: no ticket, no signal, and a later request starts over. */
    shutdown: reset,
  }
})
