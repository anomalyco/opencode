import { describe, expect } from "bun:test"
import { Duration, Effect, PubSub, Ref, Stream } from "effect"
import { TestClock } from "effect/testing"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { it } from "../lib/effect"

const settle = Duration.seconds(5)

// A source of file changes the test drives by hand.
const source = Effect.gen(function* () {
  const pubsub = yield* PubSub.unbounded<void>()
  return { stream: Stream.fromPubSub(pubsub), change: PubSub.publish(pubsub, undefined) }
})

const run = Effect.fnUntraced(function* () {
  const a = yield* source
  const b = yield* source
  const reloads = yield* Ref.make(0)
  yield* PluginSupervisor.settleFileChanges([a.stream, b.stream], settle, Ref.update(reloads, (n) => n + 1))
  // Let the consumers subscribe before the first change.
  yield* TestClock.adjust(0)
  return { a, b, count: Ref.get(reloads) }
})

describe("PluginSupervisor.settleFileChanges", () => {
  it.effect("a burst of saves, 3 s apart, reloads once after the quiet period", () =>
    Effect.gen(function* () {
      const { a, b, count } = yield* run()
      for (let i = 0; i < 10; i++) {
        yield* (i % 2 === 0 ? a : b).change
        yield* TestClock.adjust("3 seconds")
        expect(yield* count).toBe(0)
      }
      yield* TestClock.adjust("2 seconds")
      expect(yield* count).toBe(1)
      yield* TestClock.adjust("1 minute")
      expect(yield* count).toBe(1)
    }).pipe(Effect.scoped),
  )

  it.effect("separate saves more than the settle window apart reload separately", () =>
    Effect.gen(function* () {
      const { a, count } = yield* run()
      yield* a.change
      yield* TestClock.adjust("5 seconds")
      expect(yield* count).toBe(1)
      yield* a.change
      yield* TestClock.adjust("4 seconds")
      expect(yield* count).toBe(1)
      yield* TestClock.adjust("1 second")
      expect(yield* count).toBe(2)
    }).pipe(Effect.scoped),
  )

  it.effect("nothing reloads without a change", () =>
    Effect.gen(function* () {
      const { count } = yield* run()
      yield* TestClock.adjust("1 hour")
      expect(yield* count).toBe(0)
    }).pipe(Effect.scoped),
  )
})

describe("PluginSupervisor.fileReloadSettle", () => {
  it.effect("defaults to 5 s when unset, reads the override, and ignores invalid values", () =>
    Effect.sync(() => {
      expect(Duration.toMillis(PluginSupervisor.fileReloadSettle(""))).toBe(5000)
      expect(Duration.toMillis(PluginSupervisor.fileReloadSettle("0"))).toBe(0)
      expect(Duration.toMillis(PluginSupervisor.fileReloadSettle("1500"))).toBe(1500)
      expect(Duration.toMillis(PluginSupervisor.fileReloadSettle("-3"))).toBe(5000)
      expect(Duration.toMillis(PluginSupervisor.fileReloadSettle("soon"))).toBe(5000)
    }),
  )
})
