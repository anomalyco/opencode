import { expect, test } from "bun:test"
import { Deferred, Effect, Fiber } from "effect"
import { SessionStep } from "@opencode/core/session/runner/step"

test("withdrawal before admission never starts the tool", async () => {
  let started = false
  const result = await Effect.runPromise(
    SessionStep.withWithdrawal(
      Effect.sync(() => (started = true)),
      SessionStep.makeCancel(),
      AbortSignal.abort(),
    ).pipe(Effect.flip),
  )
  expect(result._tag).toBe("Tool.Error")
  expect(started).toBe(false)
})

test("withdrawal closes a pending worker before reporting its terminal error", async () => {
  const controller = new AbortController()
  const closed: string[] = []
  await Effect.runPromise(
    Effect.gen(function* () {
      const ready = yield* Deferred.make<void>()
      const wait = Deferred.succeed(ready, undefined).pipe(
        Effect.andThen(Effect.never),
        Effect.ensuring(Effect.sync(() => closed.push("closed"))),
      )
      const worker = yield* SessionStep.withWithdrawal(wait, SessionStep.makeCancel(), controller.signal).pipe(
        Effect.flip,
        Effect.forkChild,
      )
      yield* Deferred.await(ready)
      controller.abort()
      controller.abort()
      expect((yield* Fiber.join(worker))._tag).toBe("Tool.Error")
      expect(closed).toEqual(["closed"])
    }),
  )
})

test("cooperative withdrawal preserves the worker's actual result", async () => {
  const controller = new AbortController()
  const cancel = SessionStep.makeCancel()
  await Effect.runPromise(
    Effect.gen(function* () {
      const ready = yield* Deferred.make<void>()
      const work = Deferred.succeed(ready, undefined).pipe(Effect.andThen(cancel.effect), Effect.as("partial output"))
      const worker = yield* SessionStep.withWithdrawal(work, cancel, controller.signal).pipe(Effect.forkChild)
      yield* Deferred.await(ready)
      controller.abort()
      expect(yield* Fiber.join(worker)).toBe("partial output")
    }),
  )
})
