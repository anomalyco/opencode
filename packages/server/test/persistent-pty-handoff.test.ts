import { describe, expect } from "bun:test"
import { ServerHandoff } from "@opencode/core/codemode/handoff-signal"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Cause, Deferred, Duration, Effect, Exit, Fiber } from "effect"
import { TestClock } from "effect/testing"
import { it } from "../../core/test/lib/effect"
import { makePersistentPtyHandoff } from "../src/handlers/persistent-pty-handoff"

const handoff = { directory: "/tmp/pty", instanceID: "instance", ticket: "next", expiresAt: Date.now() + 120_000 }

const make = (
  pty: () => Effect.Effect<typeof handoff | null, PersistentPty.UnavailableError>,
  signal: ServerHandoff.Interface,
  options: {
    readonly timeout?: Duration.Input | null
    readonly prepare?: () => Effect.Effect<unknown>
    readonly discard?: () => Effect.Effect<void>
  } = {},
) =>
  makePersistentPtyHandoff({
    pty: { handoff: pty },
    handoff: signal,
    ...options,
  })

describe("persistent PTY handoff endpoint", () => {
  it.effect("marks a handoff in flight and runs its Code Mode hook even when no daemon answers", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      const order: string[] = []
      const endpoint = yield* make(() => Effect.sync(() => void order.push("pty")).pipe(Effect.as(null)), signal, {
        prepare: () =>
          Effect.sync(() => {
            order.push("prepare")
            expect(signal.active()).toBe(true)
          }),
      })

      expect(yield* endpoint.handoff).toEqual({ handoff: null })
      expect(order).toEqual(["prepare", "pty"])
      expect(signal.active()).toBe(true)
    }),
  )

  it.effect("clears the signal and allows a retry when the daemon handoff fails", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      const failure = new PersistentPty.UnavailableError({ message: "daemon gone" })
      let calls = 0
      const endpoint = yield* make(() => {
        calls += 1
        return calls === 1 ? Effect.fail(failure) : Effect.succeed(handoff)
      }, signal)

      expect(Exit.isFailure(yield* Effect.exit(endpoint.handoff))).toBe(true)
      expect(signal.active()).toBe(false)
      expect(yield* endpoint.handoff).toEqual({ handoff })
      expect(calls).toBe(2)
      expect(signal.active()).toBe(true)
    }),
  )

  it.effect("clears the signal before it discards the scripts a failed handoff saved", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      const order: string[] = []
      const activeWhileDiscarding: boolean[] = []
      const endpoint = yield* make(
        () => Effect.fail(new PersistentPty.UnavailableError({ message: "daemon gone" })),
        signal,
        {
          prepare: () => Effect.sync(() => void order.push("prepare")),
          discard: () =>
            Effect.sync(() => {
              order.push("discard")
              activeWhileDiscarding.push(signal.active())
            }),
        },
      )

      expect(Exit.isFailure(yield* Effect.exit(endpoint.handoff))).toBe(true)
      expect(order).toEqual(["prepare", "discard"])
      // The signal is cleared first, so a run released by the discard settles as failed work rather than staying
      // unsettled as if the next server were still taking it over.
      expect(activeWhileDiscarding).toEqual([false])
      expect(signal.active()).toBe(false)
    }),
  )

  it.effect("keeps the scripts a successful handoff saved", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      let discarded = false
      const endpoint = yield* make(() => Effect.succeed(handoff), signal, {
        prepare: () => Effect.void,
        discard: () => Effect.sync(() => void (discarded = true)),
      })

      expect(yield* endpoint.handoff).toEqual({ handoff })
      expect(discarded).toBe(false)
      expect(signal.active()).toBe(true)
    }),
  )

  it.effect("caps the daemon handoff and clears the signal when it takes too long", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      const endpoint = yield* make(() => Effect.never, signal, { timeout: Duration.millis(10) })
      const fiber = yield* Effect.exit(endpoint.handoff).pipe(Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("9 millis")
      expect(fiber.pollUnsafe()).toBeUndefined()
      yield* TestClock.adjust("1 millis")
      const exit = yield* Fiber.join(fiber)
      expect(Exit.isFailure(exit)).toBe(true)
      if (Exit.isFailure(exit)) expect(Cause.pretty(exit.cause)).toContain("handoff preparation timed out")
      expect(signal.active()).toBe(false)
    }),
  )

  it.effect("leaves a slow daemon handoff uncapped when no Code Mode work needs the budget", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      const slow = () => Effect.sleep(Duration.millis(20)).pipe(Effect.as(handoff))
      const capped = yield* make(slow, signal, { timeout: Duration.millis(5) })
      const cappedFiber = yield* Effect.exit(capped.handoff).pipe(Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("5 millis")
      expect(Exit.isFailure(yield* Fiber.join(cappedFiber))).toBe(true)
      expect(signal.active()).toBe(false)

      const uncapped = yield* make(slow, signal, { timeout: null })
      const uncappedFiber = yield* uncapped.handoff.pipe(Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("20 millis")
      expect(yield* Fiber.join(uncappedFiber)).toEqual({ handoff })
      expect(signal.active()).toBe(true)
    }),
  )

  it.effect("leaves a slow daemon handoff uncapped when Code Mode prepared no scripts", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      // Well past the default cap, which only applies when Code Mode prepared scripts.
      const slow = () => Effect.sleep(Duration.minutes(10)).pipe(Effect.as(handoff))
      const uncapped = yield* make(slow, signal, { prepare: () => Effect.succeed(false) })
      const uncappedFiber = yield* uncapped.handoff.pipe(Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("10 minutes")
      expect(yield* Fiber.join(uncappedFiber)).toEqual({ handoff })
      expect(signal.active()).toBe(true)

      // A hook that reports nothing is treated the same as no hook.
      const silent = yield* make(slow, signal, { prepare: () => Effect.void })
      const silentFiber = yield* silent.handoff.pipe(Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("10 minutes")
      expect(yield* Fiber.join(silentFiber)).toEqual({ handoff })
    }),
  )

  it.effect("caps the daemon handoff by default when Code Mode prepared scripts", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      const endpoint = yield* make(() => Effect.never, signal, { prepare: () => Effect.succeed(true) })
      const fiber = yield* Effect.exit(endpoint.handoff).pipe(Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("1 second")
      const exit = yield* Fiber.join(fiber)
      expect(Exit.isFailure(exit)).toBe(true)
      if (Exit.isFailure(exit)) expect(Cause.pretty(exit.cause)).toContain("handoff preparation timed out")
      expect(signal.active()).toBe(false)
    }),
  )

  it.effect("single-flights concurrent requests", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      const started = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      let calls = 0
      const endpoint = yield* make(
        () =>
          Effect.sync(() => void (calls += 1)).pipe(
            Effect.andThen(Deferred.succeed(started, undefined)),
            Effect.andThen(Deferred.await(release)),
            Effect.as(handoff),
          ),
        signal,
      )

      const first = yield* Effect.forkChild(endpoint.handoff)
      yield* Deferred.await(started)
      const second = yield* Effect.forkChild(endpoint.handoff)
      yield* Deferred.succeed(release, undefined)
      expect(yield* Fiber.join(first)).toEqual({ handoff })
      expect(yield* Fiber.join(second)).toEqual({ handoff })
      expect(calls).toBe(1)
      expect(signal.active()).toBe(true)
    }),
  )

  it.effect("shutdown clears the signal before cancelling the scripts a handoff saved when the client falls back", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      const activeWhileDiscarding: boolean[] = []
      const endpoint = yield* make(() => Effect.succeed(handoff), signal, {
        prepare: () => Effect.void,
        discard: () => Effect.sync(() => void activeWhileDiscarding.push(signal.active())),
      })

      expect(yield* endpoint.handoff).toEqual({ handoff })
      yield* endpoint.shutdown
      expect(activeWhileDiscarding).toEqual([false])
      expect(signal.active()).toBe(false)
    }),
  )

  it.effect("shutdown clears the signal and a later request prepares a new handoff", () =>
    Effect.gen(function* () {
      const signal = yield* ServerHandoff.make({ ttl: Duration.seconds(10) })
      let calls = 0
      const endpoint = yield* make(
        () =>
          Effect.sync(() => {
            calls += 1
            return handoff
          }),
        signal,
      )

      expect(yield* endpoint.handoff).toEqual({ handoff })
      expect(signal.active()).toBe(true)
      yield* endpoint.shutdown
      expect(signal.active()).toBe(false)

      expect(yield* endpoint.handoff).toEqual({ handoff })
      expect(calls).toBe(2)
      expect(signal.active()).toBe(true)
    }),
  )
})
