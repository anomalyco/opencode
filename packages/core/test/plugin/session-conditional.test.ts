import { expect } from "bun:test"
import { Effect } from "effect"
import { Flag } from "@opencode/core/flag"
import { Plugin } from "@opencode/core/plugin"
import { fromPromise } from "@opencode/plugin/promise/adapter"
import { testEffect } from "../lib/effect"
import { makePluginTestLayer } from "./fixture"

for (const enabled of [true, false]) {
  const it = testEffect(
    makePluginTestLayer(undefined, undefined, [
      Flag.node.replace(Flag.testLayer([], { overrides: enabled ? "conditional_wake" : "-conditional_wake" })),
    ]),
  )

  it.effect(
    `Promise plugins ${enabled ? "can use" : "cannot bypass the flag for"} conditional synthetic admission`,
    () =>
      Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        const results: string[] = []
        yield* plugins.activate([
          {
            ...fromPromise({
              id: "conditional-synthetic",
              async setup(ctx) {
                const created = await ctx.session.create({ title: "Conditional notice", agent: "build" })
                const input = {
                  sessionID: created.id,
                  text: "Plugin notice",
                  experimental: { wakeIfIdle: { agent: "build" } },
                }
                if (!enabled) {
                  await expect(ctx.session.syntheticConditional(input)).rejects.toThrow("Conditional wake is disabled")
                  results.push("disabled")
                  return
                }
                const result = await ctx.session.syntheticConditional(input)
                results.push(result.admitted.payload.text)
                results.push(result.wake.started ? "started" : result.wake.reason)
              },
            }),
            revision: "1",
          },
        ])
        expect(results).toEqual(enabled ? ["Plugin notice", "started"] : ["disabled"])
      }),
  )
}
