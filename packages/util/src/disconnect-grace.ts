export * as DisconnectGrace from "./disconnect-grace.js"

import { Deferred, Duration, Effect, Fiber, Option, Scope } from "effect"

/** How long a disconnected client-provided tool source keeps its tools listed while waiting for a reconnect. */
export const DISCONNECT_GRACE_MS = 60_000

/** How long an in-gap tool call waits for a reconnecting client-provided tool source before failing. */
export const RECONNECT_WAIT_MS = 5_000

export interface Grace<K> {
  /** Starts (or replaces) the disconnect grace window for `key`, running `onExpire` if it does not reconnect in time. */
  readonly start: (key: K, onExpire: Effect.Effect<void>) => Effect.Effect<void>
  /** Stops the expiry timer for `key` while keeping in-gap callers waiting until `resolve` or `cancel`. */
  readonly hold: (key: K) => Effect.Effect<void>
  /** Ends the grace window for `key` after a reconnect, waking waiting callers with `true`. */
  readonly resolve: (key: K) => Effect.Effect<void>
  /** Ends the grace window for `key` without a reconnect, waking waiting callers with `false`. */
  readonly cancel: (key: K) => Effect.Effect<void>
  /** Whether `key` currently has an active grace window (including while a reconnect is completing). */
  readonly has: (key: K) => boolean
  /** Waits up to `RECONNECT_WAIT_MS` for `key` to reconnect; returns `true` only when it reconnected. */
  readonly wait: (key: K) => Effect.Effect<boolean>
}

type Slot = {
  readonly waiter: Deferred.Deferred<boolean>
  timer: Fiber.Fiber<void> | undefined
}

export const make = <K>(scope: Scope.Scope): Effect.Effect<Grace<K>> =>
  Effect.gen(function* () {
    const pending = new Map<K, Slot>()
    let closed = false

    const stop = (slot: Slot, reconnected: boolean) => {
      const timer = slot.timer
      slot.timer = undefined
      return (timer ? Fiber.interrupt(timer) : Effect.void).pipe(
        Effect.andThen(Deferred.succeed(slot.waiter, reconnected)),
        Effect.asVoid,
      )
    }

    const finish = (key: K, reconnected: boolean) =>
      Effect.suspend(() => {
        const slot = pending.get(key)
        if (!slot) return Effect.void
        pending.delete(key)
        return stop(slot, reconnected)
      })

    yield* Scope.addFinalizer(
      scope,
      Effect.suspend(() => {
        closed = true
        const entries = Array.from(pending.values())
        pending.clear()
        return Effect.forEach(entries, (slot) => stop(slot, false), { discard: true })
      }),
    )

    return {
      start: (key, onExpire) =>
        Effect.suspend(() => {
          if (closed) return Effect.void
          const previous = pending.get(key)
          const slot: Slot = { waiter: Deferred.makeUnsafe<boolean>(), timer: undefined }
          pending.set(key, slot)
          const expiry = Effect.sleep(Duration.millis(DISCONNECT_GRACE_MS)).pipe(
            Effect.andThen(
              Effect.suspend(() => {
                if (closed || pending.get(key) !== slot) return Effect.void
                pending.delete(key)
                slot.timer = undefined
                return Deferred.succeed(slot.waiter, false).pipe(Effect.andThen(onExpire))
              }),
            ),
            Effect.catchCause((cause) => Effect.logWarning("Disconnect grace expiry failed", cause)),
          )
          return (previous ? stop(previous, false) : Effect.void).pipe(
            Effect.andThen(Effect.forkIn(expiry, scope)),
            Effect.flatMap((fiber) => {
              if (closed || pending.get(key) !== slot) return Fiber.interrupt(fiber)
              slot.timer = fiber
              return Effect.void
            }),
          )
        }),
      hold: (key) =>
        Effect.suspend(() => {
          const slot = pending.get(key)
          if (!slot?.timer) return Effect.void
          const timer = slot.timer
          slot.timer = undefined
          return Fiber.interrupt(timer)
        }),
      resolve: (key) => finish(key, true),
      cancel: (key) => finish(key, false),
      has: (key) => pending.has(key),
      wait: (key) =>
        Effect.suspend(() => {
          const slot = pending.get(key)
          if (!slot) return Effect.succeed(false)
          return Deferred.await(slot.waiter).pipe(
            Effect.timeoutOption(Duration.millis(RECONNECT_WAIT_MS)),
            Effect.map(Option.getOrElse(() => false)),
          )
        }),
    }
  })