export * as SessionRunCoordinator from "./run-coordinator.js"

import { withoutParentSpan } from "@opencode/util/observability/tracing"
import { Cause, Deferred, Effect, Exit, Fiber, FiberSet, Scope } from "effect"
import type { Promotable } from "./inbox.js"

/** Serializes execution for each key while allowing different keys to run concurrently. */
export interface Coordinator<Key, E, Reason = never> {
  /** Snapshots keys with an execution owned by this coordinator. */
  readonly active: Effect.Effect<ReadonlySet<Key>>
  /** Snapshots keys genuinely draining: owned and not stopping. Settlement windows are excluded. */
  readonly draining: Effect.Effect<ReadonlySet<Key>>
  /** Snapshots non-stopping keys, including their settlement window until the settled hook completes. */
  readonly activeNonStopping: Effect.Effect<ReadonlySet<Key>>
  /** Checks ownership for one key, including cleanup and terminal settlement. */
  readonly isActive: (key: Key) => Effect.Effect<boolean>
  /** The scope of an active non-stopping execution for the key, if any. */
  readonly scope: (key: Key) => Effect.Effect<Promotable | undefined>
  /**
   * Starts an execution while idle, or joins the active execution and returns its exit.
   * `continued` starts it inside an interrupted turn instead of at fresh work.
   */
  readonly run: (key: Key, options?: { readonly continued?: boolean }) => Effect.Effect<void, E>
  /** Rings the doorbell with the scope the recorded work needs, then pokes the key. */
  readonly wake: (key: Key, scope?: Promotable) => Effect.Effect<void>
  /**
   * Checks the doorbell without ringing it: an idle key whose doorbell rings starts an execution;
   * an active one checks again before it settles.
   */
  readonly poke: (key: Key) => Effect.Effect<void>
  /**
   * Stops the active execution. Idle or already stopping keys are not interrupted again, though
   * an in-memory doorbell is still silenced. Resolves once the interruption is accepted, not
   * when cleanup settles: the execution fiber finishes its finalizers and settled hook on its own
   * time. Returns whether an active execution was interrupted. Callers silence a durable doorbell
   * themselves, atomically with this call; the default in-memory doorbell is silenced here.
   */
  readonly interrupt: (key: Key, reason?: Reason) => Effect.Effect<boolean>
  /** Why the key's execution is being stopped, once `interrupt` stopped it; undefined for teardown or when running. */
  readonly interruption: (key: Key) => Reason | undefined
  /** Resolves once no execution is active for the key. Returns immediately when already idle and never starts work. */
  readonly awaitIdle: (key: Key) => Effect.Effect<void>
}

/** Where a key's owed drains are recorded, with the scope each needs. */
export interface Doorbell<Key> {
  readonly ring: (key: Key, scope: Promotable) => Effect.Effect<void>
  readonly peek: (key: Key) => Effect.Effect<Promotable | undefined>
  /**
   * Clears the doorbell for the next drain of a busy period, returning its scope. `live` must be
   * read atomically with the clear: once it is false the execution is stopping, and the doorbell
   * belongs to whoever stopped it.
   */
  readonly take: (key: Key, live: () => boolean) => Effect.Effect<Promotable | undefined>
}

/**
 * What the started hook decided: the first drain's scope, `"silenced"` when the doorbell went
 * quiet before the execution could take it (the busy period ends without draining or settling),
 * or nothing to let the coordinator take the doorbell itself.
 */
export type Started = Promotable | "silenced" | { readonly scope: Promotable; readonly taken?: Promotable } | void

/**
 * One execution is a busy period for one key: one fiber that drains from the first wake until
 * the key would stay idle. The doorbell records work that needs a drain; the loop takes it after
 * each drain, and settlement checks it again, so work recorded at any point either joins this
 * busy period or starts the next one. `recheck` marks a poke that arrived while settlement was
 * reading the doorbell, and `interruptEpoch` an interrupt that silenced it meanwhile: either
 * makes settlement read again. `done` resolves joiners with this execution's exit.
 */
type Execution<E, Reason> = {
  readonly done: Deferred.Deferred<void, E>
  /** Whether the started hook let the execution drain; false when it ended silenced. */
  readonly claimed: Deferred.Deferred<boolean>
  owner?: Fiber.Fiber<void>
  scope: Promotable
  taken: Promotable | undefined
  stopping: boolean
  interruptionReason?: Reason
  recheck: boolean
  interruptEpoch: number
}

/**
 * ```text
 *              poke (rung) | run
 *      idle ──────────────────────▶ execution (one fiber)
 *                                     drain ⟲ doorbell taken after a drain
 *                                     │ exit (settled hook runs)
 *      doorbell quiet ◀───────────────┴───────▶ doorbell rings
 *      idle, waiters get exit                  successor execution,
 *                                              waiters get this exit
 * ```
 */
export const make = <Key, E, Reason = never>(options: {
  readonly drain: (
    key: Key,
    force: boolean,
    scope: Promotable,
    continued: boolean,
    taken: Promotable | undefined,
  ) => Effect.Effect<void, E>
  /**
   * Runs once when a process-local busy period begins, before its first drain. An unforced start
   * must take the doorbell: return its scope, or `"silenced"` when it no longer rings. Once `live`
   * is false an interrupt overtook the start, and the doorbell belongs to it: take nothing.
   */
  readonly started?: (key: Key, force: boolean, live: () => boolean) => Effect.Effect<Started>
  /**
   * Runs in the execution fiber for every exit of an execution that drained, including
   * interruption, after the final drain and before the execution settles (waiters resolve after
   * it completes).
   */
  readonly settled?: (key: Key, exit: Exit.Exit<void, E>, reason?: Reason) => Effect.Effect<void>
  /** Defaults to an in-memory doorbell, for callers without durable state. */
  readonly doorbell?: Doorbell<Key>
  /**
   * Silences the doorbell when nothing is left for it to drain, atomically with that check, and
   * returns whether it did. Settlement asks after a failed execution before starting a successor.
   */
  readonly silenceIdle?: (key: Key) => Effect.Effect<boolean>
}): Effect.Effect<Coordinator<Key, E, Reason>, never, Scope.Scope> =>
  Effect.gen(function* () {
    const executions = new Map<Key, Execution<E, Reason>>()
    let closed = false
    const fork = yield* FiberSet.makeRuntime<never, void, never>().pipe(withoutParentSpan)
    // Registered after the fiber set so scope close flips this first (finalizers run LIFO), preventing a
    // settling execution from starting a successor on a closing runtime.
    yield* Effect.addFinalizer(() => Effect.sync(() => void (closed = true)))
    const memory = new Map<Key, Promotable>()
    const doorbell: Doorbell<Key> = options.doorbell ?? {
      // "input" subsumes "steer".
      ring: (key, scope) => Effect.sync(() => void memory.set(key, memory.get(key) === "input" ? "input" : scope)),
      peek: (key) => Effect.sync(() => memory.get(key)),
      take: (key, live) =>
        Effect.sync(() => {
          if (!live()) return undefined
          const scope = memory.get(key)
          memory.delete(key)
          return scope
        }),
    }

    const loop = (
      key: Key,
      execution: Execution<E, Reason>,
      force: boolean,
      continued: boolean,
    ): Effect.Effect<void, E> =>
      Effect.suspend(() => options.drain(key, force, execution.scope, continued, execution.taken)).pipe(
        Effect.andThen(
          Effect.suspend(() => {
            if (execution.stopping) return Effect.void
            return doorbell
              .take(key, () => !execution.stopping)
              .pipe(
                Effect.flatMap((next) => {
                  // A doorbell taken just before a stop belongs to the stopped intent.
                  if (execution.stopping || next === undefined) return Effect.void
                  execution.scope = next
                  execution.taken = next
                  // Trampoline so drains that complete synchronously cannot grow the stack.
                  return Effect.yieldNow.pipe(Effect.andThen(loop(key, execution, false, false)))
                }),
              )
          }),
        ),
      )

    const begin = (key: Key, execution: Execution<E, Reason>, force: boolean) =>
      (options.started?.(key, force, () => !execution.stopping) ?? Effect.succeed<Started>(undefined)).pipe(
        Effect.flatMap(
          (started): Effect.Effect<{ readonly scope: Promotable; readonly taken?: Promotable } | undefined> => {
            if (started === "silenced") return Effect.succeed(undefined)
            if (started !== undefined) return Effect.succeed(typeof started === "string" ? { scope: started } : started)
            if (force) return Effect.succeed({ scope: "input" as const })
            return doorbell
              .take(key, () => !execution.stopping)
              .pipe(Effect.map((scope) => (scope === undefined ? undefined : { scope })))
          },
        ),
      )

    const start = (key: Key, force: boolean, continued = false) => {
      const execution: Execution<E, Reason> = {
        done: Deferred.makeUnsafe<void, E>(),
        claimed: Deferred.makeUnsafe<boolean>(),
        scope: "input",
        taken: undefined,
        stopping: false,
        recheck: false,
        interruptEpoch: 0,
      }
      if (closed) {
        Deferred.doneUnsafe(execution.claimed, Exit.succeed(false))
        Deferred.doneUnsafe(execution.done, Exit.void)
        return execution
      }
      executions.set(key, execution)
      // The leading yield lets `owner` be assigned before the drain can settle, and keeps
      // failing self-waking executions from growing the stack across successor starts.
      // Drains start one tick after wake; callers observe progress through events or run.
      // An interrupt that lands before the first drain still waits for the started hook, so the
      // settled hook always sees the busy period it terminates.
      execution.owner = fork(
        Effect.uninterruptibleMask((restore) =>
          Effect.yieldNow.pipe(
            Effect.andThen(
              begin(key, execution, force).pipe(
                Effect.flatMap((started) => {
                  if (started !== undefined) execution.scope = started.scope
                  Deferred.doneUnsafe(execution.claimed, Exit.succeed(started !== undefined))
                  // Silenced by an interrupt: let it land so waiters see the interrupt exit.
                  if (started === undefined) return execution.stopping ? restore(Effect.void) : Effect.void
                  execution.taken = started.taken
                  return restore(loop(key, execution, force, continued)).pipe(
                    Effect.onExit((exit) =>
                      Effect.sync(() => {
                        execution.owner = undefined
                      }).pipe(
                        Effect.andThen(options.settled?.(key, exit, execution.interruptionReason) ?? Effect.void),
                      ),
                    ),
                  )
                }),
              ),
            ),
          ),
        ).pipe(
          Effect.onExit((exit) => settle(key, execution, exit)),
          Effect.exit,
          Effect.asVoid,
        ),
      )
      return execution
    }

    // A doorbell that survives the execution loop (rung after the loop decided to end, or
    // during failure or interruption cleanup) starts a fresh execution for the remaining work.
    // Teardown leaves the doorbell to the next process.
    const settle = (key: Key, execution: Execution<E, Reason>, exit: Exit.Exit<void, E>) => {
      execution.owner = undefined
      Deferred.doneUnsafe(execution.claimed, Exit.succeed(true))
      const teardown = Exit.isFailure(exit) && Cause.hasInterrupts(exit.cause) && !execution.stopping
      // A failed or defective drain may already have taken the work its doorbell rang for: with nothing left to
      // drain, a successor would only publish an empty turn over the failure.
      const failed = Exit.isFailure(exit) && !Cause.hasInterrupts(exit.cause)
      const check = (): Effect.Effect<Promotable | undefined> =>
        Effect.suspend(() => {
          const epoch = execution.interruptEpoch
          execution.recheck = false
          return doorbell.peek(key).pipe(
            Effect.flatMap((next) => {
              if (execution.interruptEpoch !== epoch) return check()
              if (next === undefined && execution.recheck) return check()
              if (next === undefined || !failed || options.silenceIdle === undefined) return Effect.succeed(next)
              return options
                .silenceIdle(key)
                .pipe(Effect.flatMap((silenced) => (silenced ? check() : Effect.succeed(next))))
            }),
          )
        })
      const finish = (): Effect.Effect<void> =>
        (teardown ? Effect.succeed(undefined as Promotable | undefined) : check()).pipe(
          Effect.catchCause((cause) =>
            Effect.logError("Failed to check the doorbell after an execution", cause).pipe(Effect.as(undefined)),
          ),
          Effect.flatMap((next) =>
            Effect.flatMap(
              Effect.sync(() => {
                if (closed) return "closed" as const
                // Fold the final recheck and map mutation into this synchronous callback so a poke
                // cannot slip between deciding there is no successor and deleting the execution.
                if (!teardown && execution.recheck) return "retry" as const
                if (next !== undefined) start(key, false)
                else executions.delete(key)
                Deferred.doneUnsafe(execution.done, exit)
                return "done" as const
              }),
              (result) =>
                result === "retry"
                  ? finish()
                  : result === "closed"
                    ? Effect.sync(() => {
                        executions.delete(key)
                        Deferred.doneUnsafe(execution.done, exit)
                      })
                    : Effect.void,
            ),
          ),
        )
      return finish()
    }

    const isActive = (key: Key) => Effect.sync(() => executions.has(key))
    const scope = (key: Key) =>
      Effect.sync(() => {
        const execution = executions.get(key)
        return execution && !execution.stopping ? execution.scope : undefined
      })

    const run = (key: Key, runOptions?: { readonly continued?: boolean }): Effect.Effect<void, E> =>
      Effect.suspend(() => {
        const execution = executions.get(key)
        if (execution !== undefined) {
          // A stopping execution refuses joiners, and so does one whose drains already ended: its settled hook has
          // decided and reported its outcome without this caller's work. Wait it out, then run fresh, joining the
          // successor a late doorbell starts.
          if (execution.stopping || execution.owner === undefined)
            return Deferred.await(execution.done).pipe(Effect.ignoreCause, Effect.andThen(run(key, runOptions)))
          // An execution that found its doorbell silenced never drains: run after it, unless an
          // interrupt silenced it, which stopped this joiner's run too.
          return Deferred.await(execution.claimed).pipe(
            Effect.flatMap((claimed) => {
              if (!claimed || execution.stopping) return Deferred.await(execution.done)
              // A forced resume joining an active unforced steer execution widens the busy period
              // so queued prompts are not left behind.
              if (!runOptions?.continued && execution.owner !== undefined && execution.scope === "steer") {
                return doorbell.ring(key, "input").pipe(
                  Effect.tap(() =>
                    Effect.sync(() => {
                      execution.recheck = true
                    }),
                  ),
                  Effect.andThen(Deferred.await(execution.done)),
                )
              }
              return Deferred.await(execution.done)
            }),
          )
        }
        return Deferred.await(start(key, true, runOptions?.continued).done)
      })

    const poke = (key: Key) =>
      Effect.suspend(() => {
        const execution = executions.get(key)
        if (execution !== undefined) {
          execution.recheck = true
          return Effect.void
        }
        return doorbell.peek(key).pipe(
          Effect.map((scope) => {
            const current = executions.get(key)
            if (current !== undefined) current.recheck = true
            else if (scope !== undefined) start(key, false)
          }),
        )
      })

    const wake = (key: Key, scope: Promotable = "input") => doorbell.ring(key, scope).pipe(Effect.andThen(poke(key)))

    const interrupt = (key: Key, reason?: Reason): Effect.Effect<boolean> =>
      Effect.sync(() => {
        // Wakes recorded so far belong to the interrupted intent, even when idle or already
        // stopping. Wakes arriving during cleanup are new admissions and restart normally at settle.
        if (options.doorbell === undefined) memory.delete(key)
        const execution = executions.get(key)
        if (execution === undefined) return false
        // Makes a settlement reading the doorbell read it again after this silencing.
        execution.interruptEpoch++
        // Already stopping, or the settlement window: the owner exited but the settled hook has
        // not finished. The terminal outcome is already decided, so no reason attaches.
        if (execution.stopping || execution.owner === undefined) return false
        execution.stopping = true
        execution.interruptionReason = reason
        // Fire and forget: nobody benefits from waiting out cleanup here, and callers like
        // the interrupt endpoint must acknowledge immediately even when finalizers are slow.
        fork(Fiber.interrupt(execution.owner))
        return true
      })

    // One execution's `done` already spans coalesced continuations; re-check after it
    // settles to cover a successor execution started by a late doorbell.
    const awaitIdle = (key: Key): Effect.Effect<void> =>
      Effect.suspend(() => {
        const execution = executions.get(key)
        if (execution === undefined) return Effect.void
        return Deferred.await(execution.done).pipe(Effect.ignoreCause, Effect.andThen(awaitIdle(key)))
      })

    const interruption = (key: Key) => executions.get(key)?.interruptionReason

    const draining = Effect.sync(
      () =>
        new Set(
          [...executions.entries()].flatMap(([key, execution]) =>
            execution.owner !== undefined && !execution.stopping ? [key] : [],
          ),
        ),
    )

    const activeNonStopping = Effect.sync(
      () => new Set([...executions.entries()].flatMap(([key, execution]) => (execution.stopping ? [] : [key]))),
    )

    return {
      active: Effect.sync(() => new Set(executions.keys())),
      draining,
      activeNonStopping,
      isActive,
      scope,
      run,
      wake,
      poke,
      interrupt,
      interruption,
      awaitIdle,
    }
  })
