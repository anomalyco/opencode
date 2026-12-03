import { expect } from "bun:test"
import { Effect, type Scope } from "effect"
import { Command } from "@opencode/core/command"
import { Plugin } from "@opencode/core/plugin"
import { testEffect } from "./lib/effect"
import { PluginTestLayer } from "./plugin/fixture"

const it = testEffect(PluginTestLayer)

it.live("does not replay surviving transforms inside a swapped plugin's disposal", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    const duringCleanup: Array<{ at: string; run: number }> = []
    let inCleanup = false
    let runs = 0

    const transformA = (ctx: Parameters<Plugin.Generation["effect"]>[0]) =>
      ctx.command.transform((editor) => {
        editor.add({ name: "a", execute: () => Effect.void })
        const run = ++runs
        if (inCleanup) duringCleanup.push({ at: "cleanup", run })
      })
    const a = {
      id: "a",
      revision: "1",
      effect: (ctx: Parameters<Plugin.Generation["effect"]>[0]) => transformA(ctx),
    }
    const b = {
      id: "b",
      revision: "1",
      effect: (ctx: Parameters<Plugin.Generation["effect"]>[0]) =>
        Effect.gen(function* () {
          const registrations: Array<{ dispose: Effect.Effect<void> }> = []
          for (const index of [1, 2])
            registrations.push(
              yield* ctx.command.transform((editor) => {
                editor.add({ name: `b${index}`, execute: () => Effect.void })
              }),
            )
          // The Promise bridge freezes the activation-time context and runs the cleanup's
          // dispose() calls from it in fresh fibers (packages/plugin/src/promise/adapter.ts),
          // so from the State's perspective these arrive from outside the swap batch.
          const runtime = yield* Effect.context<Scope.Scope>()
          yield* Effect.addFinalizer(() =>
            Effect.promise(async () => {
              inCleanup = true
              try {
                for (const registration of registrations) await Effect.runPromiseWith(runtime)(registration.dispose)
              } finally {
                inCleanup = false
              }
            }),
          )
        }),
    }

    yield* plugins.activate([a, b])
    expect((yield* commands.list()).map((command) => command.name).sort()).toEqual(["a", "b1", "b2"])

    yield* plugins.activate([a])
    expect((yield* commands.list()).map((command) => command.name).sort()).toEqual(["a"])
    expect(duringCleanup).toEqual([])
  }),
)
