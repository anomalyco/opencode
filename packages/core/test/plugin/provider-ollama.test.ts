import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { OllamaPlugin, make } from "@opencode/core/plugin/provider/ollama"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { Provider } from "@opencode/core/provider"
import { Document, Event, Info } from "@opencode/schema/config"
import { describe, expect } from "bun:test"
import { Duration, Effect, Layer, Schema } from "effect"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(Layer.merge(PluginTestLayer, Config.testLayer()))
const decode = Schema.decodeUnknownSync(Info)
const decodeShowRequest = Schema.decodeUnknownSync(Schema.Struct({ model: Schema.String }))

const addPlugin = Effect.fn(function* (origin: string, interval: Duration.Input = "1 hour") {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* make(origin, interval).effect(host)
})

describe("OllamaPlugin", () => {
  it.live("skips unconfigured default local discovery when the location has no local execution plane", () =>
    Effect.gen(function* () {
      const plugin = yield* Plugin.Service
      const host = yield* PluginHost.make(plugin, "test")
      const providers = yield* Provider.Service
      yield* OllamaPlugin.effect(host).pipe(Effect.provideService(Environment.Service, Environment.bare()))
      yield* Effect.promise(() => Bun.sleep(20))
      expect(yield* providers.get(Provider.ID.make("ollama"))).toBeUndefined()
    }),
  )

  it.live("discovers local completion models and native metadata", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const requests: Array<{ method: string; path: string; model?: string }> = []
        return {
          requests,
          server: Bun.serve({
            port: 0,
            fetch: async (request) => {
              const path = new URL(request.url).pathname
              // Servers and proxies that do not serve `/api/ps`.
              if (path === "/api/ps") return new Response("Not found", { status: 404 })
              if (request.method === "GET") {
                requests.push({ method: request.method, path })
                return Response.json({
                  models: [
                    summary("gemma3:4b", "gemma-digest", "gemma3"),
                    summary("qwen3.8:capped", "capped-digest", "qwen38"),
                    summary("qwen3:over-trained", "over-digest", "qwen3"),
                    summary("qwen3.5:mlx", "mlx-digest", "qwen3_5"),
                    summary("unknown-context", "unknown-digest"),
                    summary("nomic-embed", "embed-digest"),
                    summary("removed-model", "removed-digest"),
                  ],
                })
              }
              const body = decodeShowRequest(await request.json())
              requests.push({ method: request.method, path, model: body.model })
              if (body.model === "removed-model") return new Response("Not found", { status: 404 })
              return Response.json(
                body.model === "gemma3:4b"
                  ? {
                      capabilities: ["completion", "tools", "vision"],
                      model_info: { "gemma3.context_length": 131_072 },
                    }
                  : body.model === "qwen3.8:capped"
                    ? show({
                        family: "qwen38",
                        capabilities: ["completion", "tools"],
                        context: 262_144,
                        parameters: 'num_ctx                        16384\nstop                           "<|im_end|>"',
                      })
                    : body.model === "qwen3:over-trained"
                      ? show({
                          family: "qwen3",
                          capabilities: ["completion"],
                          context: 40_960,
                          parameters: "num_ctx                        131072",
                        })
                      : body.model === "qwen3.5:mlx"
                        ? show({
                            family: "qwen3_5",
                            capabilities: ["completion", "tools"],
                            context: 262_144,
                            parameters: "num_ctx                        4096",
                            runner: "mlx",
                          })
                        : body.model === "unknown-context"
                          ? show({ family: "unknown", capabilities: ["completion"], context: 0 })
                          : show({ family: "nomic-bert", capabilities: ["embedding"], context: 8192 }),
              )
            },
          }),
        }
      }),
      ({ requests, server }) =>
        Effect.gen(function* () {
          const providers = yield* Provider.Service
          const modelState = yield* Model.Service
          const providerID = Provider.ID.make("ollama")
          expect(OllamaPlugin.id).toBe("opencode.provider.ollama")
          expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.ollama")
          yield* addPlugin(server.url.origin)
          const model = yield* eventually(
            modelState.get(providerID, Model.ID.make("gemma3:4b")),
            (item) => item !== undefined,
          )

          expect(yield* providers.get(providerID)).toEqual({
            id: providerID,
            name: "Ollama",
            activation: "enabled",
            package: "@opencode/ai/providers/openai-compatible",
            settings: { baseURL: `${server.url.origin}/v1`, provider: "ollama", apiKey: "" },
          })
          expect(model).toMatchObject({
            modelID: "gemma3:4b",
            name: "gemma3:4b",
            family: "gemma3",
            capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
            limit: { context: 131_072, output: 32_000 },
          })
          expect(yield* modelState.get(providerID, Model.ID.make("qwen3.8:capped"))).toMatchObject({
            limit: { context: 16_384 },
          })
          expect(yield* modelState.get(providerID, Model.ID.make("qwen3:over-trained"))).toMatchObject({
            limit: { context: 40_960 },
          })
          expect(yield* modelState.get(providerID, Model.ID.make("qwen3.5:mlx"))).toMatchObject({
            limit: { context: 262_144 },
          })
          expect(yield* modelState.get(providerID, Model.ID.make("unknown-context"))).toMatchObject({
            limit: { context: 200_000, output: 32_000 },
          })
          expect(yield* modelState.get(providerID, Model.ID.make("nomic-embed"))).toBeUndefined()
          expect(requests).toContainEqual({ method: "GET", path: "/api/tags" })
          expect(requests).toContainEqual({ method: "POST", path: "/api/show", model: "gemma3:4b" })
          expect(requests).toContainEqual({ method: "POST", path: "/api/show", model: "nomic-embed" })
          expect(requests).toContainEqual({ method: "POST", path: "/api/show", model: "removed-model" })
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("refreshes changed digests and retains inventory through transient failures", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = { digest: "digest-1", context: 32_768, fail: false }
        const requests = { tags: 0, show: 0 }
        return {
          state,
          requests,
          server: Bun.serve({
            port: 0,
            fetch: async (request) => {
              if (new URL(request.url).pathname === "/api/ps") return Response.json({ models: [] })
              if (request.method === "GET") {
                requests.tags++
                if (state.fail) return new Response("unavailable", { status: 503 })
                return Response.json({ models: [summary("qwen3:8b", state.digest, "qwen3")] })
              }
              decodeShowRequest(await request.json())
              requests.show++
              return Response.json(
                show({ family: "qwen3", capabilities: ["completion", "tools"], context: state.context }),
              )
            },
          }),
        }
      }),
      ({ state, requests, server }) =>
        Effect.gen(function* () {
          const modelState = yield* Model.Service
          const providerID = Provider.ID.make("ollama")
          const modelID = Model.ID.make("qwen3:8b")
          yield* addPlugin(server.url.origin, "5 millis")
          yield* eventually(modelState.get(providerID, modelID), (model) => model?.limit.context === 32_768)
          yield* eventually(
            Effect.sync(() => requests.tags),
            (count) => count >= 2,
          )
          expect(requests.show).toBe(1)

          state.digest = "digest-2"
          state.context = 65_536
          yield* eventually(modelState.get(providerID, modelID), (model) => model?.limit.context === 65_536)
          expect(requests.show).toBe(2)

          state.fail = true
          yield* Effect.promise(() => Bun.sleep(30))
          expect((yield* modelState.get(providerID, modelID))?.limit.context).toBe(65_536)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("uses the window a loaded model runs with and keeps it after the model unloads", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = { loaded: [] as Array<{ digest: string; context_length: number }>, polls: 0 }
        return {
          state,
          server: Bun.serve({
            port: 0,
            fetch: async (request) => {
              const path = new URL(request.url).pathname
              if (path === "/api/ps") {
                state.polls++
                return Response.json({ models: state.loaded })
              }
              if (request.method === "GET")
                return Response.json({
                  models: [
                    summary("qwen3.8:27b", "qwen-digest"),
                    summary("qwen3.8:16k", "capped-digest"),
                    summary("qwen3.5:mlx", "mlx-digest", "qwen3_5"),
                  ],
                })
              const body = decodeShowRequest(await request.json())
              return Response.json(
                show({
                  family: body.model === "qwen3.5:mlx" ? "qwen3_5" : "qwen38",
                  capabilities: ["completion", "tools"],
                  context: 262_144,
                  runner: body.model === "qwen3.5:mlx" ? "mlx" : undefined,
                  parameters: body.model === "qwen3.8:16k" ? "num_ctx 16384" : undefined,
                }),
              )
            },
          }),
        }
      }),
      ({ state, server }) =>
        Effect.gen(function* () {
          const modelState = yield* Model.Service
          const providerID = Provider.ID.make("ollama")
          const modelID = Model.ID.make("qwen3.8:27b")
          yield* addPlugin(server.url.origin, "5 millis")
          yield* eventually(modelState.get(providerID, modelID), (model) => model?.limit.context === 262_144)

          state.loaded = [
            { digest: "qwen-digest", context_length: 32_768 },
            { digest: "capped-digest", context_length: 8192 },
            { digest: "mlx-digest", context_length: 4096 },
          ]
          yield* eventually(modelState.get(providerID, modelID), (model) => model?.limit.context === 32_768)
          // The MLX runner reports its memory hint but accepts prompts up to the trained length.
          expect((yield* modelState.get(providerID, Model.ID.make("qwen3.5:mlx")))?.limit.context).toBe(262_144)
          // Another client loaded it with its own `num_ctx`; OpenCode's requests still run with the Modelfile's.
          expect((yield* modelState.get(providerID, Model.ID.make("qwen3.8:16k")))?.limit.context).toBe(16_384)

          state.loaded = []
          const polls = state.polls
          yield* eventually(
            Effect.sync(() => state.polls),
            (count) => count >= polls + 3,
          )
          expect((yield* modelState.get(providerID, modelID))?.limit.context).toBe(32_768)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live(
    "reloads layered endpoint and bearer authentication settings",
    () =>
      Effect.acquireUseRelease(
        Effect.sync(() => {
          const requests: Array<{ authorization: string | null; method: string; path: string }> = []
          return {
            requests,
            initial: Bun.serve({
              port: 0,
              fetch: async (request) => {
                if (request.method === "GET")
                  return Response.json({ models: [summary("initial-model", "initial-digest")] })
                decodeShowRequest(await request.json())
                return Response.json(show({ capabilities: ["completion"], context: 4096 }))
              },
            }),
            configured: Bun.serve({
              port: 0,
              fetch: async (request) => {
                requests.push({
                  authorization: request.headers.get("authorization"),
                  method: request.method,
                  path: new URL(request.url).pathname,
                })
                if (request.method === "GET")
                  return Response.json({ models: [summary("configured-model", "configured-digest")] })
                decodeShowRequest(await request.json())
                return Response.json(show({ capabilities: ["completion", "vision"], context: 65_536 }))
              },
            }),
          }
        }),
        ({ requests, initial, configured }) =>
          Effect.gen(function* () {
            const bus = yield* Bus.Service
            const providers = yield* Provider.Service
            const modelState = yield* Model.Service
            const config = yield* Config.Test
            const providerID = Provider.ID.make("ollama")
            yield* addPlugin(initial.url.origin)
            yield* eventually(
              modelState.get(providerID, Model.ID.make("initial-model")),
              (model) => model !== undefined,
            )

            const baseURL = `${configured.url.origin}/proxy/v1`
            yield* config.setEntries([configuration({ baseURL, apiKey: "old" }), configuration({ apiKey: "secret" })])
            yield* bus.publish(Event.Updated, {})
            yield* eventually(
              modelState.get(providerID, Model.ID.make("configured-model")),
              (model) => model !== undefined,
            )
            expect(requests).toContainEqual({ authorization: "Bearer secret", method: "GET", path: "/proxy/api/tags" })
            expect(requests).toContainEqual({ authorization: "Bearer secret", method: "POST", path: "/proxy/api/show" })
            expect(yield* modelState.get(providerID, Model.ID.make("initial-model"))).toBeUndefined()
            expect((yield* providers.get(providerID))?.settings).toEqual({
              baseURL,
              provider: "ollama",
              apiKey: "secret",
            })

            requests.splice(0)
            yield* config.setEntries([configuration({ baseURL, apiKey: "secret" }), configuration({ apiKey: null })])
            yield* bus.publish(Event.Updated, {})
            yield* eventually(providers.get(providerID), (provider) => provider?.settings?.apiKey === "")
            expect(requests).toContainEqual({ authorization: null, method: "GET", path: "/proxy/api/tags" })
            expect(requests).toContainEqual({ authorization: null, method: "POST", path: "/proxy/api/show" })

            requests.splice(0)
            const apiBaseURL = `${configured.url.origin}/proxy/api`
            yield* config.setEntries([configuration({ baseURL: apiBaseURL, apiKey: "api-secret" })])
            yield* bus.publish(Event.Updated, {})
            yield* eventually(providers.get(providerID), (provider) => provider?.settings?.baseURL === apiBaseURL)
            expect(requests).toContainEqual({
              authorization: "Bearer api-secret",
              method: "GET",
              path: "/proxy/api/tags",
            })
            expect(requests).toContainEqual({
              authorization: "Bearer api-secret",
              method: "POST",
              path: "/proxy/api/show",
            })
          }),
        ({ initial, configured }) => Effect.promise(() => Promise.all([initial.stop(true), configured.stop(true)])),
      ),
    10_000,
  )
})

function summary(model: string, digest: string, family = "llama") {
  return {
    name: model,
    model,
    modified_at: "2026-01-01T00:00:00Z",
    size: 1_000_000,
    digest,
    details: {
      format: "gguf",
      family,
      families: [family],
      parameter_size: "8B",
      quantization_level: "Q4_K_M",
    },
  }
}

function show(input: {
  family?: string
  capabilities: string[]
  context: number
  parameters?: string
  runner?: string
}) {
  const family = input.family ?? "llama"
  return {
    parameters: input.parameters ?? "temperature 0.7",
    details: {
      parent_model: "",
      format: input.runner === "mlx" ? "safetensors" : "gguf",
      family,
      families: [family],
      parameter_size: "8B",
      quantization_level: input.runner === "mlx" ? "nvfp4" : "Q4_K_M",
      ...(input.runner ? { runner: input.runner } : {}),
    },
    capabilities: input.capabilities,
    model_info: {
      "general.architecture": family,
      [`${family}.context_length`]: input.context,
    },
  }
}

function configuration(settings: Record<string, string | null>) {
  return new Document({
    type: "document",
    info: decode({ providers: { ollama: { settings } } }),
  })
}
