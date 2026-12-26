import { Config } from "@opencode/core/config"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { make, SplashPlugin } from "@opencode/core/plugin/provider/splash"
import { Provider } from "@opencode/core/provider"
import { Document, Info } from "@opencode/schema/config"
import { describe, expect } from "bun:test"
import { Duration, Effect, Layer, Schema } from "effect"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(Layer.merge(PluginTestLayer, Config.testLayer()))
const decode = Schema.decodeUnknownSync(Info)
const providerID = Provider.ID.make("splash")

const addPlugin = Effect.fn(function* (origin: string, interval: Duration.Input = "1 hour") {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* make(origin, interval).effect(host)
})

// Config's plugin activates after the built-in provider plugins, as it does in the app.
const installConfig = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
})

const configure = Effect.fn(function* (providers: unknown) {
  const config = yield* Config.Test
  yield* config.setEntries([new Document({ type: "document", info: decode({ providers }) })])
})

// What Splash reports about one served model: the context the engine started with, whether the chat template
// takes images or PDFs, and what it does with each reasoning effort. Unreported fields are left out.
const remoteModel = (id: string, overrides: Record<string, unknown> = {}) => ({
  id,
  object: "model",
  created: 0,
  owned_by: "splash",
  max_model_len: 131_072,
  context_length: 131_072,
  vision: false,
  input_modalities: ["text"],
  limits: { pdf_pages: 8 },
  reasoning: { thinks: null, efforts: [], default: null },
  ...overrides,
})

describe("SplashPlugin", () => {
  it.live("discovers the models Splash serves with their context, vision and reasoning", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => ({
        server: Bun.serve({
          port: 0,
          fetch: (request) =>
            new URL(request.url).pathname === "/health"
              ? Response.json({ status: "ok" })
              : Response.json({
                  object: "list",
                  data: [
                    remoteModel("qwen-coder", {
                      max_model_len: 262_144,
                      context_length: 262_144,
                      vision: true,
                      input_modalities: ["text", "image", "pdf"],
                      reasoning: { thinks: true, efforts: ["low", "high", "xhigh"], default: "high" },
                    }),
                    remoteModel("granite"),
                    remoteModel("foreign-model", { owned_by: "vllm" }),
                  ],
                }),
        }),
      })),
      ({ server }) =>
        Effect.gen(function* () {
          const providers = yield* Provider.Service
          const modelState = yield* Model.Service
          expect(SplashPlugin.id).toBe("opencode.provider.splash")
          expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.splash")
          yield* addPlugin(server.url.origin)

          const qwen = yield* eventually(
            modelState.get(providerID, Model.ID.make("qwen-coder")),
            (model) => model !== undefined,
          )
          expect(yield* providers.get(providerID)).toEqual({
            id: providerID,
            name: "Splash",
            package: "@opencode/ai/providers/openai-compatible",
            settings: { baseURL: `${server.url.origin}/v1`, provider: "splash", apiKey: "" },
            activation: "enabled",
          })
          expect(qwen).toMatchObject({
            modelID: "qwen-coder",
            name: "qwen-coder",
            capabilities: { tools: false, input: ["text", "image", "pdf"], output: ["text"] },
            // The launcher-style budget: output capped at 32_768, input keeps the remainder of the window.
            limit: { context: 262_144, input: 229_376, output: 32_768 },
          })
          // "none" is always sendable where the template reasons, so it leads the reported efforts.
          expect(qwen?.variants.map((variant): string => variant.id)).toEqual(["none", "low", "high", "xhigh"])
          // The text-only model reports no reasoning control, and falls back to max_model_len for its context.
          expect(
            yield* eventually(modelState.get(providerID, Model.ID.make("granite")), (model) => model !== undefined),
          ).toMatchObject({
            capabilities: { input: ["text"], output: ["text"] },
            limit: { context: 131_072, input: 98_304, output: 32_768 },
          })
          expect((yield* modelState.get(providerID, Model.ID.make("granite")))?.variants).toEqual([])
          // Models another server owns are left out; the rest stay sorted by id.
          expect(yield* modelState.get(providerID, Model.ID.make("foreign-model"))).toBeUndefined()
          expect(
            (yield* modelState.all())
              .filter((model) => model.providerID === providerID)
              .map((model): string => model.id),
          ).toEqual(["granite", "qwen-coder"])
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("waits for health before publishing models", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = { healthy: false, models: 0 }
        return {
          state,
          server: Bun.serve({
            port: 0,
            fetch: (request) => {
              const path = new URL(request.url).pathname
              if (path === "/health") return new Response(null, { status: state.healthy ? 200 : 503 })
              state.models++
              return Response.json({ object: "list", data: [remoteModel("qwen-coder")] })
            },
          }),
        }
      }),
      ({ state, server }) =>
        Effect.gen(function* () {
          const providers = yield* Provider.Service
          const modelState = yield* Model.Service
          yield* addPlugin(server.url.origin, "5 millis")
          yield* Effect.promise(() => Bun.sleep(20))
          // The engine is still starting: discovery stops at the health check and never reads the model list.
          expect(yield* providers.get(providerID)).toBeUndefined()
          expect(state.models).toBe(0)

          state.healthy = true
          expect(
            yield* eventually(
              modelState.get(providerID, Model.ID.make("qwen-coder")),
              (model) => model !== undefined,
            ),
          ).toBeDefined()
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("keeps configured overrides over the discovered model", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => ({
        server: Bun.serve({
          port: 0,
          fetch: (request) =>
            new URL(request.url).pathname === "/health"
              ? Response.json({ status: "ok" })
              : Response.json({
                  object: "list",
                  data: [
                    remoteModel("qwen-coder", {
                      context_length: 262_144,
                      vision: true,
                      input_modalities: ["text", "image", "pdf"],
                      reasoning: { thinks: true, efforts: ["low", "high", "xhigh"], default: "high" },
                    }),
                  ],
                }),
        }),
      })),
      ({ server }) =>
        Effect.gen(function* () {
          const modelState = yield* Model.Service
          yield* configure({
            splash: {
              models: {
                "qwen-coder": { name: "Splash Coder", limit: { context: 1_048_576 } },
              },
            },
          })
          yield* addPlugin(server.url.origin)
          yield* installConfig()

          // Config applies before discovery finishes too, so wait for the overlay over the discovered model.
          const model = yield* eventually(
            modelState.get(providerID, Model.ID.make("qwen-coder")),
            (item) => item?.name === "Splash Coder" && item?.capabilities.input.includes("pdf") === true,
          )
          expect(model).toMatchObject({
            name: "Splash Coder",
            capabilities: { input: ["text", "image", "pdf"] },
            // The configured context replaces the discovered one; the discovered budgets remain.
            limit: { context: 1_048_576, input: 229_376, output: 32_768 },
          })
          // Config edits the model's fields, not the reasoning controls discovery found.
          expect(model?.variants.map((variant): string => variant.id)).toEqual(["none", "low", "high", "xhigh"])
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("refreshes when the server starts serving a different report", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = {
          models: [
            remoteModel("qwen-coder", {
              context_length: 262_144,
              reasoning: { thinks: true, efforts: ["low", "high", "xhigh"], default: "high" },
            }),
          ],
        }
        return {
          state,
          server: Bun.serve({
            port: 0,
            fetch: (request) =>
              new URL(request.url).pathname === "/health"
                ? Response.json({ status: "ok" })
                : Response.json({ object: "list", data: state.models }),
          }),
        }
      }),
      ({ state, server }) =>
        Effect.gen(function* () {
          const modelState = yield* Model.Service
          yield* addPlugin(server.url.origin, "5 millis")
          const first = yield* eventually(
            modelState.get(providerID, Model.ID.make("qwen-coder")),
            (model) => model !== undefined,
          )
          expect(first?.limit.context).toBe(262_144)
          expect(first?.variants.map((variant): string => variant.id)).toEqual(["none", "low", "high", "xhigh"])

          // The engine restarts with a smaller context and a template that no longer switches reasoning.
          state.models = [remoteModel("qwen-coder", { context_length: 65_536 })]
          const next = yield* eventually(
            modelState.get(providerID, Model.ID.make("qwen-coder")),
            (model) => model?.limit.context === 65_536,
          )
          // Below the cap the budget follows the quarter-of-context split.
          expect(next?.limit).toMatchObject({ context: 65_536, input: 49_152, output: 16_384 })
          expect(next?.variants).toEqual([])
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("discovers from the configured base URL instead of the default origin", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => ({
        server: Bun.serve({
          port: 0,
          fetch: (request) =>
            new URL(request.url).pathname === "/health"
              ? Response.json({ status: "ok" })
              : Response.json({ object: "list", data: [remoteModel("qwen-coder")] }),
        }),
      })),
      ({ server }) =>
        Effect.gen(function* () {
          const providers = yield* Provider.Service
          const modelState = yield* Model.Service
          yield* configure({ splash: { settings: { baseURL: `${server.url.origin}/v1` } } })
          // The default origin points at a dead port: discovery only succeeds if the configured URL wins.
          yield* addPlugin("http://127.0.0.1:9")

          expect(
            yield* eventually(modelState.get(providerID, Model.ID.make("qwen-coder")), (model) => model !== undefined),
          ).toBeDefined()
          expect((yield* providers.get(providerID))?.settings?.baseURL).toBe(`${server.url.origin}/v1`)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )
})