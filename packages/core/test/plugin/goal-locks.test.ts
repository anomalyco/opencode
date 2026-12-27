import { describe, expect } from "bun:test"
import { Deferred, Effect, Fiber, Layer } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { GoalPlugin } from "@opencode/core/plugin/goal"
import { Session } from "@opencode/core/session"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { it } from "../lib/effect"

const sessionID = Session.ID.make("ses_root")
const layer = AppNodeBuilder.build(LayerNode.group([GoalPlugin.locksNode]), [])
const locks = (memoMap: Layer.MemoMap) =>
  Effect.gen(function* () {
    const context = yield* Layer.buildWithMemoMap(layer, memoMap, yield* Effect.scope)
    return yield* GoalPlugin.Locks.pipe(Effect.provide(context))
  })

describe("goal plugin locks", () => {
  it.live("does not share goal locks between hosts in one isolate", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const first = yield* locks(yield* Layer.makeMemoMap)
        const second = yield* locks(yield* Layer.makeMemoMap)
        const held = yield* Deferred.make<void>()
        const release = yield* Deferred.make<void>()
        const holder = yield* first
          .withLock(sessionID)(Deferred.succeed(held, undefined).pipe(Effect.andThen(Deferred.await(release))))
          .pipe(Effect.forkChild)
        yield* Deferred.await(held)
        expect(yield* second.withLock(sessionID)(Effect.succeed("ran")).pipe(Effect.timeout("1 second"))).toBe("ran")
        yield* Deferred.succeed(release, undefined)
        yield* Fiber.join(holder)
      }),
    ),
  )

  it.live("shares goal locks across Locations of one host", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const memoMap = yield* Layer.makeMemoMap
        expect(yield* locks(memoMap)).toBe(yield* locks(memoMap))
      }),
    ),
  )
})
