import { expect } from "bun:test"
import { Deferred, Effect, Exit, Fiber } from "effect"
import { Command } from "@opencode/core/command"
import { Plugin } from "@opencode/core/plugin"
import { State } from "@opencode/core/state"
import { fromPromise } from "@opencode/plugin/promise/adapter"
import { testEffect } from "./lib/effect"
import { PluginTestLayer } from "./plugin/fixture"

const it = testEffect(PluginTestLayer)

for (const shutdown of [false, true]) {
  it.live(`batches Promise registration disposal during ${shutdown ? "shutdown" : "a plugin swap"}`, () =>
    Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      const commands = yield* Command.Service
      const duringCleanup: number[] = []
      let inCleanup = false
      let runs = 0
      const a = {
        id: "a",
        revision: "1",
        effect: (ctx: Parameters<Plugin.Generation["effect"]>[0]) =>
          ctx.command.transform((editor) => {
            editor.add({ name: "a", execute: () => Effect.void })
            runs++
            if (inCleanup) duringCleanup.push(runs)
          }),
      }
      const b = {
        ...fromPromise({
          id: "b",
          async setup(ctx) {
            const registrations = await Promise.all(
              [1, 2].map((index) =>
                ctx.command.transform((editor) => {
                  editor.add({ name: `b${index}`, execute: async () => {} })
                }),
              ),
            )
            return async () => {
              inCleanup = true
              try {
                await Promise.all(registrations.map((registration) => registration.dispose()))
              } finally {
                inCleanup = false
              }
            }
          },
        }),
        revision: "1",
      }

      yield* plugins.activate([a, b])
      expect((yield* commands.list()).map((command) => command.name).sort()).toEqual(["a", "b1", "b2"])
      duringCleanup.length = 0

      if (shutdown) yield* plugins.close(Exit.void)
      if (!shutdown) {
        yield* plugins.activate([a])
        expect((yield* commands.list()).map((command) => command.name)).toEqual(["a"])
      }
      expect(duringCleanup).toEqual([])
    }),
  )
}

it.live("does not let another State join a plugin State shutdown batch", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const observed: number[] = []
    const unrelated = State.create({
      initial: () => ({ value: 0 }),
      editor: (state) => state,
      notify: (state) => Effect.sync(() => void observed.push(state.value)),
    })
    const entered = yield* Deferred.make<void>()
    const release = yield* Deferred.make<void>()
    const context = yield* Effect.context<never>()
    yield* plugins.activate([
      {
        ...fromPromise({
          id: "shutdown-gate",
          async setup(ctx) {
            const registration = await ctx.command.transform((editor) => {
              editor.add({ name: "shutdown-gate", execute: async () => {} })
            })
            return async () => {
              await Effect.runPromiseWith(context)(Deferred.succeed(entered, undefined))
              await Effect.runPromiseWith(context)(Deferred.await(release))
              await registration.dispose()
            }
          },
        }),
        revision: "1",
      },
    ])
    const closing = yield* plugins.close(Exit.void).pipe(Effect.forkChild({ startImmediately: true }))
    yield* Deferred.await(entered)
    yield* unrelated.transform((state) => {
      state.value++
    })
    const during = [...observed]
    yield* Deferred.succeed(release, undefined)
    yield* Fiber.join(closing)
    yield* unrelated.reload()
    expect(during).toEqual([1])
    expect(observed).toEqual([1, 1])
  }),
)
