import { Config } from "@opencode/core/config"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { make } from "@opencode/core/plugin/provider/omlx"
import { Provider } from "@opencode/core/provider"
import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(Layer.merge(PluginTestLayer, Config.testLayer()))
const providerID = Provider.ID.make("omlx")

const serve = (status: unknown) =>
  Effect.acquireRelease(
    Effect.sync(() =>
      Bun.serve({
        port: 0,
        fetch: (request) => {
          if (new URL(request.url).pathname === "/v1/models/status")
            return status === undefined ? new Response(null, { status: 401 }) : Response.json(status)
          return Response.json({
            object: "list",
            data: [
              { id: "Qwen3.8-27B", object: "model", owned_by: "omlx", model_type: "vlm", max_model_len: 262_144 },
              { id: "text-only", object: "model", owned_by: "omlx", model_type: "llm", max_model_len: 32_768 },
              { id: "foreign", object: "model", owned_by: "vllm", max_model_len: 4096 },
            ],
          })
        },
      }),
    ),
    (server) => Effect.promise(() => server.stop(true)),
  )

const addPlugin = Effect.fn(function* (origin: string) {
  const plugin = yield* Plugin.Service
  yield* make(origin, "1 hour").effect(yield* PluginHost.make(plugin, "test"))
})

describe("OmlxPlugin", () => {
  it.live("discovers oMLX models with the reasoning levels their templates accept", () =>
    Effect.gen(function* () {
      const server = yield* serve({
        models: [
          { id: "Qwen3.8-27B", reasoning_levels: ["off", "low", "xhigh"], max_tokens: 32_768 },
          { id: "text-only-MLX-4bit", model_alias: "text-only", reasoning_levels: ["high"], max_tokens: null },
          { id: "Unrelated", reasoning_levels: null },
        ],
      })
      const models = yield* Model.Service
      expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.omlx")
      yield* addPlugin(server.url.origin)

      const model = yield* eventually(
        models.get(providerID, Model.ID.make("Qwen3.8-27B")),
        (item) => item !== undefined,
      )
      expect(model).toMatchObject({
        capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
        limit: { context: 262_144, output: 32_768 },
      })
      expect(model?.variants.map((variant) => [variant.id, variant.settings?.reasoningEffort])).toEqual([
        ["off", "off"],
        ["low", "low"],
        ["xhigh", "xhigh"],
      ])
      expect(yield* models.get(providerID, Model.ID.make("text-only"))).toMatchObject({
        capabilities: { input: ["text"] },
        limit: { output: 32_000 },
      })
      // `/v1/models` lists this model under its alias.
      expect((yield* models.get(providerID, Model.ID.make("text-only")))?.variants).toMatchObject([
        { id: "high", settings: { reasoningEffort: "high" } },
      ])
      expect(yield* models.get(providerID, Model.ID.make("foreign"))).toBeUndefined()
    }).pipe(Effect.scoped),
  )

  it.live("lists models without variants when the model status refuses", () =>
    Effect.gen(function* () {
      const server = yield* serve(undefined)
      const models = yield* Model.Service
      yield* addPlugin(server.url.origin)
      const model = yield* eventually(
        models.get(providerID, Model.ID.make("Qwen3.8-27B")),
        (item) => item !== undefined,
      )
      expect(model?.variants).toEqual([])
    }).pipe(Effect.scoped),
  )
})
