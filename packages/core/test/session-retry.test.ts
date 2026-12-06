import { describe, expect } from "bun:test"
import { Bus } from "@opencode/core/bus"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRetry } from "@opencode/core/session/retry"
import { SessionSchema } from "@opencode/core/session/schema"
import { Effect, Fiber, Stream } from "effect"
import { TestClock } from "effect/testing"
import { testEffect } from "./lib/effect"

const it = testEffect(AppNodeBuilder.build(LayerNode.group([SessionRetry.node, Bus.node])))
const target = {
  sessionID: SessionSchema.ID.make("ses_retry"),
  assistantMessageID: SessionMessage.ID.make("msg_retry"),
  attempt: 2,
}

const startWait = Effect.fnUntraced(function* (input: SessionRetry.Target = target) {
  const retries = yield* SessionRetry.Service
  const bus = yield* Bus.Service
  const scheduled = yield* bus.subscribe(SessionEvent.RetryScheduled).pipe(
    Stream.filter((event) => event.data.sessionID === input.sessionID),
    Stream.take(1),
    Stream.runDrain,
    Effect.forkChild({ startImmediately: true }),
  )
  const wait = yield* retries
    .wait({ ...input, delay: 3_600_000, error: { type: "provider.transport", message: "Try later" } })
    .pipe(Effect.forkChild({ startImmediately: true }))
  yield* Fiber.join(scheduled)
  return wait
})

describe("SessionRetry", () => {
  it.effect("accepts a retry during countdown publication before the sleep starts", () =>
    Effect.gen(function* () {
      const retries = yield* SessionRetry.Service
      const bus = yield* Bus.Service
      yield* Effect.acquireRelease(
        bus.project(SessionEvent.RetryScheduled, (event) =>
          retries.retry(event.data).pipe(
            Effect.tap((retried) => Effect.sync(() => expect(retried).toBe(true))),
            Effect.asVoid,
          ),
        ),
        (unsubscribe) => unsubscribe,
      )
      const wait = yield* startWait()
      yield* Fiber.join(wait)
    }),
  )

  it.effect("wakes a visible countdown without advancing time and consumes the request once", () =>
    Effect.gen(function* () {
      const retries = yield* SessionRetry.Service
      const wait = yield* startWait()
      expect(yield* retries.retry(target)).toBe(true)
      expect(yield* retries.retry(target)).toBe(false)
      yield* Fiber.join(wait)
    }),
  )

  it.effect("preserves the automatic timeout and removes the finished wait", () =>
    Effect.gen(function* () {
      const retries = yield* SessionRetry.Service
      const wait = yield* startWait()
      yield* TestClock.adjust("1 hour")
      yield* Fiber.join(wait)
      expect(yield* retries.retry(target)).toBe(false)
    }),
  )

  it.effect("does not wake another session, message or retry attempt", () =>
    Effect.gen(function* () {
      const retries = yield* SessionRetry.Service
      const wait = yield* startWait()
      const other = { ...target, sessionID: SessionSchema.ID.make("ses_other") }
      const second = yield* startWait(other)
      expect(yield* retries.retry({ ...target, assistantMessageID: SessionMessage.ID.make("msg_other") })).toBe(false)
      expect(yield* retries.retry({ ...target, attempt: 1 })).toBe(false)
      expect(yield* retries.retry(target)).toBe(true)
      yield* Fiber.join(wait)
      expect(yield* retries.retry(other)).toBe(true)
      yield* Fiber.join(second)
    }),
  )

  it.effect("does not carry a consumed request into the next backoff", () =>
    Effect.gen(function* () {
      const retries = yield* SessionRetry.Service
      const first = yield* startWait()
      expect(yield* retries.retry(target)).toBe(true)
      yield* Fiber.join(first)
      const next = { ...target, attempt: 3 }
      const second = yield* startWait(next)
      expect(yield* retries.retry(target)).toBe(false)
      expect(yield* retries.retry(next)).toBe(true)
      yield* Fiber.join(second)
    }),
  )

  it.effect("removes a cancelled wait without resuming it", () =>
    Effect.gen(function* () {
      const retries = yield* SessionRetry.Service
      const wait = yield* startWait()
      yield* Fiber.interrupt(wait)
      expect(yield* retries.retry(target)).toBe(false)
      yield* TestClock.adjust("1 hour")
    }),
  )
})
