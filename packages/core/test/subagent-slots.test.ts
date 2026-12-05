import { describe, expect } from "bun:test"
import { Deferred, Effect, Fiber, Layer } from "effect"
import { SessionSchema } from "@opencode/core/session/schema"
import { SubagentSlots } from "@opencode/core/session/subagent-slots"
import { testEffect } from "./lib/effect"

const it = testEffect(Layer.empty)

const parent = SessionSchema.ID.make("ses_parent")

// A child that records when it starts and runs until the test releases it.
const child = (slots: ReturnType<typeof SubagentSlots.make>, started: string[], name: string, limit = 1) =>
  Effect.gen(function* () {
    const entered = yield* Deferred.make<void>()
    const release = yield* Deferred.make<void>()
    const fiber = yield* slots(
      parent,
      limit,
      Effect.sync(() => started.push(name)).pipe(
        Effect.andThen(Deferred.succeed(entered, undefined)),
        Effect.andThen(Deferred.await(release)),
      ),
    ).pipe(Effect.forkChild({ startImmediately: true }))
    return { fiber, entered: Deferred.await(entered), release: Deferred.succeed(release, undefined) }
  })

describe("SubagentSlots", () => {
  it.effect("runs at most the limit at once and starts waiters in arrival order", () =>
    Effect.gen(function* () {
      const slots = SubagentSlots.make()
      const started: string[] = []
      const [a, b, c, d] = yield* Effect.forEach(["a", "b", "c", "d"], (name) => child(slots, started, name, 2))
      yield* a!.entered
      yield* b!.entered
      expect(started).toEqual(["a", "b"])

      yield* b!.release
      yield* c!.entered
      expect(started).toEqual(["a", "b", "c"])

      yield* a!.release
      yield* d!.entered
      expect(started).toEqual(["a", "b", "c", "d"])
      yield* c!.release
      yield* d!.release
      yield* Effect.forEach([a!, b!, c!, d!], (item) => Fiber.join(item.fiber))
    }),
  )

  it.effect("an interrupted waiter leaves the queue without taking a slot", () =>
    Effect.gen(function* () {
      const slots = SubagentSlots.make()
      const started: string[] = []
      const a = yield* child(slots, started, "a")
      const b = yield* child(slots, started, "b")
      const c = yield* child(slots, started, "c")
      yield* a.entered

      yield* Fiber.interrupt(b.fiber)
      yield* a.release
      yield* c.entered
      expect(started).toEqual(["a", "c"])
      yield* c.release
      yield* Fiber.join(c.fiber)

      // Every slot is free again once the last child ends.
      const d = yield* child(slots, started, "d")
      yield* d.entered
      yield* d.release
      yield* Fiber.join(d.fiber)
    }),
  )

  it.effect("a child holding its parent's slot can run its own children", () =>
    Effect.gen(function* () {
      const slots = SubagentSlots.make()
      const grandchild = SessionSchema.ID.make("ses_child")
      const result = yield* slots(parent, 1, slots(grandchild, 1, Effect.succeed("grandchild done")))
      expect(result).toBe("grandchild done")
    }),
  )

  it.effect("a changed limit applies to the next child", () =>
    Effect.gen(function* () {
      const slots = SubagentSlots.make()
      const started: string[] = []
      const a = yield* child(slots, started, "a", 1)
      yield* a.entered
      const b = yield* child(slots, started, "b", 2)
      yield* b.entered
      expect(started).toEqual(["a", "b"])
      yield* a.release
      yield* b.release
      yield* Fiber.join(a.fiber)
      yield* Fiber.join(b.fiber)
    }),
  )
})
