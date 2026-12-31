import { describe, expect } from "bun:test"
import { Deferred, Effect, Exit, Fiber, Layer } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Npm } from "@opencode/util/npm"
import { PluginUpdate } from "@opencode/core/plugin/update"
import { testEffect } from "../lib/effect"

// Updates wait on `release` before finishing, so callers can overlap.
const npm = { updates: 0, release: Deferred.makeUnsafe<void>() }

const it = testEffect(
  AppNodeBuilder.build(PluginUpdate.node, [
    Npm.node.replace(
      Layer.succeed(
        Npm.Service,
        Npm.Service.of({
          add: (pkg) => Effect.succeed({ directory: "", name: pkg }),
          resolve: (name) => Effect.succeed({ directory: "", name }),
          check: (pkg) =>
            pkg === "offline@latest" ? Effect.fail(new Npm.InstallFailedError({ dir: pkg })) : Effect.succeed(true),
          update: (pkg) =>
            Effect.sync(() => npm.updates++).pipe(
              Effect.andThen(Deferred.await(npm.release)),
              Effect.as({ directory: "", name: pkg }),
            ),
          follows: () => Effect.succeed(true),
          reject: () => Effect.succeed(false),
          which: () => Effect.undefined,
        }),
      ),
    ),
  ]),
)

describe("PluginUpdate", () => {
  it.live("distinguishes a failed refresh from a current package without failing background checks", () =>
    Effect.gen(function* () {
      const updates = yield* PluginUpdate.Service
      expect(yield* updates.check("offline@latest")).toBe(false)
      expect(yield* updates.check("offline@latest", { refresh: true })).toBeUndefined()
      expect(yield* updates.check("online@latest", { refresh: true })).toBe(true)
    }),
  )

  it.live("installs a release once when updates of the same target overlap", () =>
    Effect.gen(function* () {
      const updates = yield* PluginUpdate.Service
      yield* updates.check("shared-plugin@latest")
      // Several locations sharing the plugin ask for the same update while the first is still installing.
      const fiber = yield* Effect.forEach(Array.from({ length: 4 }), () => updates.update("shared-plugin@latest"), {
        concurrency: "unbounded",
        discard: true,
      }).pipe(Effect.forkChild)
      while (npm.updates === 0) yield* Effect.yieldNow
      yield* Effect.repeat(Effect.yieldNow, { times: 10 })
      yield* Deferred.succeed(npm.release, undefined)
      yield* Fiber.join(fiber)
      expect(npm.updates).toBe(1)

      // A later update, after the first finished, installs again.
      yield* updates.update("shared-plugin@latest")
      expect(npm.updates).toBe(2)
    }),
  )

  it.live("keeps a shared update running when the caller that started it is interrupted", () =>
    Effect.gen(function* () {
      const updates = yield* PluginUpdate.Service
      npm.updates = 0
      npm.release = Deferred.makeUnsafe<void>()
      const first = yield* updates.update("joined-plugin@latest").pipe(Effect.forkChild)
      while (npm.updates === 0) yield* Effect.yieldNow
      const second = yield* updates.update("joined-plugin@latest").pipe(Effect.exit, Effect.forkChild)
      yield* Effect.repeat(Effect.yieldNow, { times: 10 })
      yield* Fiber.interrupt(first)
      yield* Deferred.succeed(npm.release, undefined)
      const exit = yield* Fiber.join(second)
      expect(Exit.isSuccess(exit)).toBe(true)
      expect(npm.updates).toBe(1)
    }),
  )
})
