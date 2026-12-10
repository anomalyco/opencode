import { describe, expect } from "bun:test"
import { Effect, Fiber, Ref, Stream } from "effect"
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
})
