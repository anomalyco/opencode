import { expect } from "bun:test"
import { Effect } from "effect"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginPromise } from "@opencode/core/plugin/promise"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)

it.live("Promise plugins read and transform LSP servers", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    let after: string[] = []
    yield* PluginPromise.fromPromise({
      id: "lsp-test",
      async setup(context) {
        await context.lsp.transform((editor) => {
          editor.set({ name: "fake", command: ["fake-lsp"], extensions: [".fake"] })
        })
        after = (await context.lsp.status()).map((server) => server.name)
      },
    }).effect(yield* PluginHost.make(plugins, "test"))
    expect(after).toContain("fake")
  }),
)
