import { describe, expect } from "bun:test"
import { Deferred, Effect, Exit, Fiber, Ref, Stream } from "effect"
import * as TestClock from "effect/testing/TestClock"
import { AIError } from "../src/effect.js"
import { polling, resultEvents, wait, type Route, type Status } from "../src/generation.js"
import { it } from "./lib/effect.js"

const jobFailed = new AIError({ reason: new AIError.InvalidOutput({ message: "Generation ended failed" }) })

/** In-memory generation route whose status advances through `statuses` on every poll. */
const scriptedRoute = (statuses: ReadonlyArray<Status["status"]>, result: string) =>
  Effect.gen(function* () {
    const polls = yield* Ref.make(0)
    // `count` is the number of polls so far; the first poll observes `statuses[0]`.
    const status = (count: number): Status => {
      const current = statuses[Math.min(Math.max(count - 1, 0), statuses.length - 1)]
      if (current === "failed") return { status: "failed", error: jobFailed }
      if (current === "completed" || current === "cancelled" || current === "expired") return { status: current }
      return { status: "running", progress: count / statuses.length }
    }
    const route: Route<string> = {
      status: Ref.updateAndGet(polls, (count) => count + 1).pipe(Effect.map(status)),
      result: Effect.gen(function* () {
        const current = status(yield* Ref.get(polls))
        if (current.status === "completed") return result
        if (current.status === "failed") return yield* current.error
        return yield* new AIError({
          reason: new AIError.InvalidOutput({ message: `Generation ended ${current.status}` }),
        })
      }),
    }
    return { route, polls }
  })

const running = { status: "running" } as const

describe("generation polling", () => {
  it.effect("polls running → completed and returns the result", () =>
    Effect.gen(function* () {
      const scripted = yield* scriptedRoute(["running", "running", "completed"], "done")
      const fiber = yield* Effect.forkChild(
        wait(
          { id: "gen_1", status: running, route: scripted.route },
          yield* polling({ poll: { interval: "1 second" } }),
        ),
      )
      yield* TestClock.adjust("3 seconds")

      expect(yield* Fiber.join(fiber)).toBe("done")
      expect(yield* Ref.get(scripted.polls)).toBe(3)
    }),
  )

  it.effect("reads the result without polling when the submission already finished", () =>
    Effect.gen(function* () {
      const scripted = yield* scriptedRoute(["completed"], "done")
      yield* Ref.set(scripted.polls, 1)
      expect(yield* wait({ id: "gen_1", status: { status: "completed" }, route: scripted.route })).toBe("done")
      expect(yield* Ref.get(scripted.polls)).toBe(1)
    }),
  )

  it.effect("fails with a Timeout reason when the generation never finishes", () =>
    Effect.gen(function* () {
      const scripted = yield* scriptedRoute(["running"], "never")
      const started = { id: "gen_1", status: running, route: scripted.route }

      const fiber = yield* Effect.forkChild(
        wait(started, yield* polling({ poll: { interval: "1 second", timeout: "5 seconds" } })).pipe(Effect.flip),
      )
      yield* TestClock.adjust("6 seconds")
      const error = yield* Fiber.join(fiber)

      expect(error).toBeInstanceOf(AIError)
      expect(error.reason._tag).toBe("Timeout")
      if (error.reason._tag === "Timeout") expect(error.reason.timeoutMs).toBe(5000)
      expect(error.message).toContain("gen_1")
      expect(yield* Ref.get(scripted.polls)).toBeGreaterThan(1)

      const subMilliFiber = yield* Effect.forkChild(
        wait(started, yield* polling({ poll: { interval: "1 second", timeout: "500 micros" } })).pipe(Effect.flip),
      )
      yield* TestClock.adjust("1 milli")
      const subMilliError = yield* Fiber.join(subMilliFiber)

      expect(subMilliError.reason).toMatchObject({ _tag: "Timeout", scope: "poll", timeoutMs: 1 })
      expect(subMilliError.isRetryable).toBe(false)
    }),
  )

  it.effect("fails an event stream at the deadline even when a status poll hangs", () =>
    Effect.gen(function* () {
      const route: Route<string> = { status: Effect.never, result: Effect.succeed("never") }
      const fiber = yield* Effect.forkChild(
        resultEvents(
          { id: "gen_1", status: running, route },
          (result) => [result],
          yield* polling({ poll: { interval: "1 second", timeout: "5 seconds" } }),
        ).pipe(Stream.runCollect, Effect.flip),
      )
      yield* TestClock.adjust("6 seconds")
      const error = yield* Fiber.join(fiber)

      expect(error.reason._tag).toBe("Timeout")
    }),
  )

  it.effect("fails an event stream at the deadline when the poll interval is longer than the timeout", () =>
    Effect.gen(function* () {
      const scripted = yield* scriptedRoute(["running"], "never")
      const fiber = yield* Effect.forkChild(
        resultEvents(
          { id: "gen_1", status: running, route: scripted.route },
          (result) => [result],
          yield* polling({ poll: { interval: "30 seconds", timeout: "10 seconds" } }),
        ).pipe(Stream.runCollect, Effect.flip),
      )
      yield* TestClock.adjust("9 seconds")
      expect(fiber.pollUnsafe()).toBeUndefined()
      yield* TestClock.adjust("1 second")
      const error = yield* Fiber.join(fiber)

      expect(error.reason._tag).toBe("Timeout")
      expect(yield* Ref.get(scripted.polls)).toBe(1)
    }),
  )

  it.effect("surfaces the route failure body for failed generations", () =>
    Effect.gen(function* () {
      const scripted = yield* scriptedRoute(["running", "failed"], "unused")
      const fiber = yield* Effect.forkChild(
        wait(
          { id: "gen_1", status: running, route: scripted.route },
          yield* polling({ poll: { interval: "1 second" } }),
        ).pipe(Effect.flip),
      )
      yield* TestClock.adjust("2 seconds")
      const error = yield* Fiber.join(fiber)

      expect(error.reason._tag).toBe("InvalidOutput")
      expect(error.message).toContain("Generation ended failed")
    }),
  )

  it.effect("streams a progress event per running poll, then the expanded result", () =>
    Effect.gen(function* () {
      const scripted = yield* scriptedRoute(["running", "running", "completed"], "done")
      const fiber = yield* Effect.forkChild(
        resultEvents(
          { id: "gen_1", status: running, route: scripted.route },
          (result) => [result],
          yield* polling({ poll: { interval: "1 second" } }),
        ).pipe(Stream.runCollect),
      )
      yield* TestClock.adjust("3 seconds")

      expect(Array.from(yield* Fiber.join(fiber))).toEqual([
        { type: "generation-progress", id: "gen_1", progress: 1 / 3 },
        { type: "generation-progress", id: "gen_1", progress: 2 / 3 },
        "done",
      ])
    }),
  )

  it.effect("cancels the upstream job when wait is interrupted during polling", () =>
    Effect.gen(function* () {
      const polled = yield* Deferred.make<void>()
      const cancelled = yield* Ref.make(0)
      const route: Route<string> = {
        status: Deferred.succeed(polled, undefined).pipe(Effect.as({ status: "running" as const })),
        result: Effect.succeed("unused"),
        cancel: Ref.update(cancelled, (n) => n + 1),
      }
      const fiber = yield* Effect.forkChild(
        wait({ id: "gen_1", status: running, route }, yield* polling({ poll: { interval: "10 seconds" } })),
        { startImmediately: true },
      )
      yield* Deferred.await(polled)
      yield* Fiber.interrupt(fiber)

      expect(Exit.hasInterrupts(yield* Fiber.await(fiber))).toBe(true)
      expect(yield* Ref.get(cancelled)).toBe(1)
    }),
  )

  it.effect("does not mask interruption when cancel fails and bounds a hung cancel", () =>
    Effect.gen(function* () {
      const polledFail = yield* Deferred.make<void>()
      const failRoute: Route<string> = {
        status: Deferred.succeed(polledFail, undefined).pipe(Effect.as({ status: "running" as const })),
        result: Effect.succeed("unused"),
        cancel: Effect.fail(new AIError({ reason: new AIError.Provider({ problem: "internal", message: "boom" }) })),
      }
      const failing = yield* Effect.forkChild(
        wait({ id: "gen_fail", status: running, route: failRoute }, yield* polling({ poll: { interval: "10 seconds" } })),
        { startImmediately: true },
      )
      yield* Deferred.await(polledFail)
      yield* Fiber.interrupt(failing)
      expect(Exit.hasInterrupts(yield* Fiber.await(failing))).toBe(true)

      const polledHang = yield* Deferred.make<void>()
      const cancelStarted = yield* Deferred.make<void>()
      const hangRoute: Route<string> = {
        status: Deferred.succeed(polledHang, undefined).pipe(Effect.as({ status: "running" as const })),
        result: Effect.succeed("unused"),
        cancel: Deferred.succeed(cancelStarted, undefined).pipe(Effect.andThen(Effect.never)),
      }
      const hanging = yield* Effect.forkChild(
        wait({ id: "gen_hang", status: running, route: hangRoute }, yield* polling({ poll: { interval: "10 seconds" } })),
        { startImmediately: true },
      )
      yield* Deferred.await(polledHang)
      const interrupting = yield* Effect.forkChild(Fiber.interrupt(hanging), { startImmediately: true })
      yield* Deferred.await(cancelStarted)
      yield* TestClock.adjust("5 seconds")
      yield* Fiber.join(interrupting)
      expect(Exit.hasInterrupts(yield* Fiber.await(hanging))).toBe(true)
    }),
  )

  it.effect("does not cancel when wait completes normally or is interrupted after reaching a terminal status", () =>
    Effect.gen(function* () {
      const cancelled = yield* Ref.make(0)
      const resultStarted = yield* Deferred.make<void>()
      const route: Route<string> = {
        status: Effect.succeed({ status: "completed" as const }),
        result: Deferred.succeed(resultStarted, undefined).pipe(Effect.andThen(Effect.never)),
        cancel: Ref.update(cancelled, (n) => n + 1),
      }
      const fiber = yield* Effect.forkChild(
        wait({ id: "gen_done", status: running, route }, yield* polling({ poll: { interval: "1 second" } })),
        { startImmediately: true },
      )
      yield* Deferred.await(resultStarted)
      yield* Fiber.interrupt(fiber)
      expect(yield* Ref.get(cancelled)).toBe(0)
    }),
  )

  it.effect("cancels the upstream job when resultEvents is interrupted or closed early while running", () =>
    Effect.gen(function* () {
      const cancelled = yield* Ref.make(0)
      const route: Route<string> = {
        status: Effect.succeed({ status: "running" as const, progress: 0.25 }),
        result: Effect.succeed("unused"),
        cancel: Ref.update(cancelled, (n) => n + 1),
      }
      const collected = yield* resultEvents(
        { id: "gen_stream", status: running, route },
        (result) => [result],
        yield* polling({ poll: { interval: "10 seconds" } }),
      ).pipe(Stream.take(1), Stream.runCollect)
      expect(Array.from(collected)).toEqual([{ type: "generation-progress", id: "gen_stream", progress: 0.25 }])
      expect(yield* Ref.get(cancelled)).toBe(1)

      // Fiber interruption mid-poll cancels too.
      const polled = yield* Deferred.make<void>()
      const interruptRoute: Route<string> = {
        status: Deferred.succeed(polled, undefined).pipe(Effect.as({ status: "running" as const })),
        result: Effect.succeed("unused"),
        cancel: Ref.update(cancelled, (n) => n + 1),
      }
      const fiber = yield* Effect.forkChild(
        resultEvents(
          { id: "gen_stream_int", status: running, route: interruptRoute },
          (result) => [result],
          yield* polling({ poll: { interval: "10 seconds" } }),
        ).pipe(Stream.runCollect),
        { startImmediately: true },
      )
      yield* Deferred.await(polled)
      yield* Fiber.interrupt(fiber)
      expect(Exit.hasInterrupts(yield* Fiber.await(fiber))).toBe(true)
      expect(yield* Ref.get(cancelled)).toBe(2)

      // A poll timeout fails without sending a spurious cancel.
      const timeoutFiber = yield* Effect.forkChild(
        resultEvents(
          { id: "gen_stream_to", status: running, route },
          (result) => [result],
          yield* polling({ poll: { interval: "10 seconds", timeout: "5 seconds" } }),
        ).pipe(Stream.runCollect, Effect.flip),
        { startImmediately: true },
      )
      yield* TestClock.adjust("5 seconds")
      expect((yield* Fiber.join(timeoutFiber)).reason._tag).toBe("Timeout")
      expect(yield* Ref.get(cancelled)).toBe(2)
    }),
  )
})
