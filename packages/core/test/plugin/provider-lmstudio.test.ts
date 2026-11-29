import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { LMStudioPlugin, make } from "@opencode/core/plugin/provider/lmstudio"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { Provider } from "@opencode/core/provider"
import { Document, Event, Info } from "@opencode/schema/config"
import { describe, expect, test } from "bun:test"
import { Duration, Effect, Layer, Schema } from "effect"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(Layer.merge(PluginTestLayer, Config.testLayer()))
const decode = Schema.decodeUnknownSync(Info)

const addPlugin = Effect.fn(function* (origin: string, interval: Duration.Input = "1 hour") {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* make(origin, interval).effect(host)
})

describe("LMStudioPlugin", () => {
  test("is registered as a built-in provider plugin", () => {
    expect(LMStudioPlugin.id).toBe("opencode.provider.lmstudio")
    expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.lmstudio")
  })

  it.live("discovers local language models with their capabilities and effective context", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: () =>
            Response.json({
              models: [
                {
                  type: "llm",
                  key: "google/gemma-4-26b-a4b",
                  display_name: "Gemma 4 26B A4B",
                  architecture: "gemma4",
                  loaded_instances: [{ config: { context_length: 32_768 } }, { config: { context_length: 16_384 } }],
                  max_context_length: 262_144,
                  capabilities: { vision: true, trained_for_tool_use: true },
                },
                {
                  type: "llm",
                  key: "deepseek-r1",
                  display_name: "DeepSeek R1",
                  architecture: "deepseek",
                  loaded_instances: [],
                  max_context_length: 131_072,
                  capabilities: { vision: false, trained_for_tool_use: false },
                },
                {
                  type: "llm",
                  key: "unknown-context",
                  display_name: "Unknown Context",
                  loaded_instances: [],
                  max_context_length: 0,
                },
                {
                  type: "embedding",
                  key: "nomic-embed",
                  display_name: "Nomic Embed",
                  loaded_instances: [],
                  max_context_length: 2048,
                },
                {
                  type: "decision",
                  key: "clef-flash",
                  display_name: "Clef Flash",
                  loaded_instances: [],
                  max_context_length: null,
                  has_vision_adapter: true,
                },
              ],
            }),
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const providers = yield* Provider.Service
          const modelState = yield* Model.Service
          yield* addPlugin(server.url.origin)
          const providerID = Provider.ID.make("lmstudio")
          const gemma = yield* eventually(
            modelState.get(providerID, Model.ID.make("google/gemma-4-26b-a4b")),
            (model) => model !== undefined,
          )

          expect(yield* providers.get(providerID)).toEqual({
            id: providerID,
            name: "LM Studio",
            activation: "enabled",
            package: "@opencode/ai/providers/openai-compatible",
            settings: { baseURL: `${server.url.origin}/v1`, provider: "lmstudio", apiKey: "" },
          })
          expect((yield* providers.available()).map((provider) => provider.id)).toContain(providerID)
          expect(gemma).toMatchObject({
            family: "gemma4",
            name: "Gemma 4 26B A4B",
            capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
            limit: { context: 16_384, output: 32_000 },
          })
          expect(yield* modelState.get(providerID, Model.ID.make("deepseek-r1"))).toMatchObject({
            capabilities: { tools: false, input: ["text"], output: ["text"] },
            limit: { context: 131_072, output: 32_000 },
          })
          expect(yield* modelState.get(providerID, Model.ID.make("unknown-context"))).toMatchObject({
            limit: { context: 200_000, output: 32_000 },
          })
          expect(yield* modelState.get(providerID, Model.ID.make("nomic-embed"))).toBeUndefined()
          expect(yield* modelState.get(providerID, Model.ID.make("clef-flash"))).toBeUndefined()
          expect(
            (yield* modelState.available(["decision"])).find((model) => model.providerID === providerID),
          ).toMatchObject({
            id: "clef-flash",
            type: "decision",
            name: "Clef Flash",
            package: "@opencode/ai/providers/openai-compatible/decisions",
            capabilities: { tools: false, input: ["text", "image"], output: ["decision"] },
            limit: { context: 200_000 },
          })
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("refreshes the catalog when LM Studio models change", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const models: Array<Record<string, unknown>> = []
        return {
          models,
          server: Bun.serve({ port: 0, fetch: () => Response.json({ models }) }),
        }
      }),
      ({ models, server }) =>
        Effect.gen(function* () {
          const providers = yield* Provider.Service
          const modelState = yield* Model.Service
          const providerID = Provider.ID.make("lmstudio")
          yield* addPlugin(server.url.origin, "5 millis")
          expect(yield* providers.get(providerID)).toBeUndefined()

          models.push({
            type: "llm",
            key: "qwen/qwen3-coder",
            display_name: "Qwen 3 Coder",
            architecture: "qwen3",
            loaded_instances: [],
            max_context_length: 65_536,
            capabilities: { vision: false, trained_for_tool_use: true },
          })
          expect(
            yield* eventually(
              modelState.get(providerID, Model.ID.make("qwen/qwen3-coder")),
              (model) => model !== undefined,
            ),
          ).toMatchObject({ name: "Qwen 3 Coder" })

          models.splice(0)
          yield* eventually(providers.get(providerID), (provider) => provider === undefined)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live(
    "discovers from configured endpoints with bearer authentication",
    () =>
      Effect.acquireUseRelease(
        Effect.sync(() => {
          const requests: Array<{ authorization: string | null; path: string }> = []
          const model = (key: string) => ({
            type: "llm",
            key,
            display_name: key,
            loaded_instances: [],
            max_context_length: 32_768,
          })
          return {
            requests,
            initial: Bun.serve({ port: 0, fetch: () => Response.json({ models: [model("initial-model")] }) }),
            configured: Bun.serve({
              port: 0,
              fetch: (request) => {
                requests.push({
                  authorization: request.headers.get("authorization"),
                  path: new URL(request.url).pathname,
                })
                return Response.json({ models: [model("configured-model")] })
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
            const providerID = Provider.ID.make("lmstudio")
            yield* addPlugin(initial.url.origin)
            yield* eventually(
              modelState.get(providerID, Model.ID.make("initial-model")),
              (model) => model !== undefined,
            )

            const baseURL = `${configured.url.origin}/proxy/v1`
            yield* config.setEntries([configuration(baseURL, "secret")])
            yield* bus.publish(Event.Updated, {})
            yield* eventually(
              modelState.get(providerID, Model.ID.make("configured-model")),
              (model) => model !== undefined,
            )

            expect(requests).toContainEqual({ authorization: "Bearer secret", path: "/proxy/api/v1/models" })
            expect(yield* modelState.get(providerID, Model.ID.make("initial-model"))).toBeUndefined()
            expect((yield* providers.get(providerID))?.settings).toEqual({
              baseURL,
              provider: "lmstudio",
              apiKey: "secret",
            })

            requests.splice(0)
            yield* config.setEntries([configuration(baseURL, "secret"), configuration(baseURL, null)])
            yield* bus.publish(Event.Updated, {})
            yield* eventually(providers.get(providerID), (provider) => provider?.settings?.apiKey === "")
            expect(requests).toContainEqual({ authorization: null, path: "/proxy/api/v1/models" })

            requests.splice(0)
            const apiBaseURL = `${configured.url.origin}/proxy/api/v1`
            yield* config.setEntries([configuration(apiBaseURL, "api-secret")])
            yield* bus.publish(Event.Updated, {})
            yield* eventually(providers.get(providerID), (provider) => provider?.settings?.baseURL === apiBaseURL)
            expect(requests).toContainEqual({ authorization: "Bearer api-secret", path: "/proxy/api/v1/models" })
          }),
        ({ initial, configured }) => Effect.promise(() => Promise.all([initial.stop(true), configured.stop(true)])),
      ),
    10_000,
  )

  it.live("discovers with a key saved through /connect as soon as it is saved", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const requests: Array<string | null> = []
        return {
          requests,
          server: Bun.serve({
            port: 0,
            fetch: (request) => {
              requests.push(request.headers.get("authorization"))
              if (request.headers.get("authorization") !== "Bearer saved-key")
                return Response.json({ error: { code: "invalid_api_key" } }, { status: 401 })
              return Response.json({
                models: [
                  {
                    type: "llm",
                    key: "secured-model",
                    display_name: "Secured",
                    loaded_instances: [],
                    max_context_length: 8192,
                  },
                ],
              })
            },
          }),
        }
      }),
      ({ requests, server }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const integrations = yield* Integration.Service
          const modelState = yield* Model.Service
          const providerID = Provider.ID.make("lmstudio")
          yield* integrations.transform((editor) => {
            editor.update(Integration.ID.make("lmstudio"), (integration) => {
              integration.name = "LMStudio"
            })
            editor.method.update({ integrationID: Integration.ID.make("lmstudio"), method: { type: "key" } })
          })
          yield* addPlugin(server.url.origin)
          yield* eventually(
            Effect.sync(() => requests.length),
            (count) => count > 0,
          )
          expect(requests).toEqual([null])

          yield* credentials.create({
            integrationID: Integration.ID.make("lmstudio"),
            value: Credential.Key.make({ type: "key", key: "saved-key" }),
          })
          yield* eventually(modelState.get(providerID, Model.ID.make("secured-model")), (model) => model !== undefined)
          expect(requests.at(-1)).toBe("Bearer saved-key")
          // The saved key stays listed under the integration, so /connect can still manage it.
          expect(yield* integrations.get(Integration.ID.make("lmstudio"))).toBeDefined()
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("keeps sending the integration's env key after models load", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        process.env.OPENCODE_TEST_LMSTUDIO_KEY = "env-key"
        const requests: Array<string | null> = []
        return {
          requests,
          server: Bun.serve({
            port: 0,
            fetch: (request) => {
              requests.push(request.headers.get("authorization"))
              if (request.headers.get("authorization") !== "Bearer env-key")
                return Response.json({ error: { code: "invalid_api_key" } }, { status: 401 })
              return Response.json({
                models: [
                  {
                    type: "llm",
                    key: "secured-model",
                    display_name: "Secured",
                    loaded_instances: [],
                    max_context_length: 8192,
                  },
                ],
              })
            },
          }),
        }
      }),
      ({ requests, server }) =>
        Effect.gen(function* () {
          const integrations = yield* Integration.Service
          const modelState = yield* Model.Service
          yield* integrations.transform((editor) => {
            editor.update(Integration.ID.make("lmstudio"), (integration) => {
              integration.name = "LMStudio"
            })
            editor.method.update({
              integrationID: Integration.ID.make("lmstudio"),
              method: { type: "env", names: ["OPENCODE_TEST_LMSTUDIO_KEY"] },
            })
          })
          yield* addPlugin(server.url.origin, "5 millis")
          yield* eventually(
            modelState.get(Provider.ID.make("lmstudio"), Model.ID.make("secured-model")),
            (model) => model !== undefined,
          )
          yield* eventually(
            Effect.sync(() => requests.length),
            (count) => count >= 3,
          )

          expect(requests.every((authorization) => authorization === "Bearer env-key")).toBe(true)
          expect(yield* integrations.get(Integration.ID.make("lmstudio"))).toBeDefined()
        }),
      ({ server }) =>
        Effect.promise(() => server.stop(true)).pipe(
          Effect.ensuring(Effect.sync(() => delete process.env.OPENCODE_TEST_LMSTUDIO_KEY)),
        ),
    ),
  )

  it.live("shares discovery requests across plugin instances", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const requests = { count: 0 }
        return {
          requests,
          server: Bun.serve({
            port: 0,
            fetch: () => {
              requests.count++
              return Response.json({
                models: [
                  {
                    type: "llm",
                    key: "shared-model",
                    display_name: "Shared Model",
                    loaded_instances: [],
                    max_context_length: 32_768,
                  },
                ],
              })
            },
          }),
        }
      }),
      ({ requests, server }) =>
        Effect.gen(function* () {
          const modelState = yield* Model.Service
          yield* addPlugin(server.url.origin)
          yield* addPlugin(server.url.origin)
          yield* eventually(
            modelState.get(Provider.ID.make("lmstudio"), Model.ID.make("shared-model")),
            (model) => model !== undefined,
          )
          expect(requests.count).toBe(1)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("replaces the credential-gated Models.dev catalog when discovery succeeds", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const models = [
          {
            type: "llm",
            key: "discovered-model",
            display_name: "Discovered Model",
            loaded_instances: [],
            max_context_length: 32_768,
          },
        ]
        return { models, server: Bun.serve({ port: 0, fetch: () => Response.json({ models }) }) }
      }),
      ({ models, server }) =>
        Effect.gen(function* () {
          const providers = yield* Provider.Service
          const modelState = yield* Model.Service
          const integrations = yield* Integration.Service
          const providerID = Provider.ID.make("lmstudio")
          yield* integrations.transform((editor) => {
            editor.update(Integration.ID.make("lmstudio"), (integration) => {
              integration.name = "LMStudio"
            })
            editor.method.update({
              integrationID: Integration.ID.make("lmstudio"),
              method: { type: "env", names: ["LMSTUDIO_API_KEY"] },
            })
          })
          yield* providers.transform((editor) => {
            editor.update(providerID, (provider) => {
              provider.name = "LMStudio"
              provider.package = "@opencode/ai/providers/openai-compatible"
              provider.integrationID = Integration.ID.make("lmstudio")
            })
            editor.models.update(providerID, Model.ID.make("static-model"), () => {})
          })

          expect((yield* providers.available()).map((provider) => provider.id)).not.toContain(providerID)
          yield* addPlugin(server.url.origin, "5 millis")
          yield* eventually(
            modelState.get(providerID, Model.ID.make("discovered-model")),
            (model) => model !== undefined,
          )

          expect(yield* integrations.get(Integration.ID.make("lmstudio"))).toBeDefined()
          expect((yield* providers.get(providerID))?.integrationID).toBeUndefined()
          expect(yield* modelState.get(providerID, Model.ID.make("static-model"))).toBeUndefined()
          expect((yield* providers.available()).map((provider) => provider.id)).toContain(providerID)

          yield* integrations.transform((editor) => {
            editor.update(Integration.ID.make("lmstudio"), (integration) => {
              integration.name = "Configured LM Studio"
            })
            editor.method.update({ integrationID: Integration.ID.make("lmstudio"), method: { type: "key" } })
          })
          expect((yield* providers.available()).map((provider) => provider.id)).toContain(providerID)

          models.splice(0)
          yield* eventually(
            providers.snapshot(),
            (snapshot) => snapshot.records.get(providerID)?.models.has(Model.ID.make("static-model")) === true,
          )
          expect(yield* modelState.get(providerID, Model.ID.make("discovered-model"))).toBeUndefined()
          expect(yield* modelState.get(providerID, Model.ID.make("static-model"))).toBeUndefined()
          expect(yield* integrations.get(Integration.ID.make("lmstudio"))).toBeDefined()
          expect((yield* providers.get(providerID))?.integrationID).toBe(Integration.ID.make("lmstudio"))
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("keeps integration available after unauthenticated discovery so a key can be added", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const requests: Array<string | null> = []
        return {
          requests,
          server: Bun.serve({
            port: 0,
            fetch: (request) => {
              requests.push(request.headers.get("authorization"))
              return Response.json({
                models: [
                  {
                    type: "llm",
                    key: "local-model",
                    display_name: "Local Model",
                    loaded_instances: [],
                    max_context_length: 32_768,
                  },
                ],
              })
            },
          }),
        }
      }),
      ({ requests, server }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const integrations = yield* Integration.Service
          const modelState = yield* Model.Service
          const providers = yield* Provider.Service
          const providerID = Provider.ID.make("lmstudio")
          const integrationID = Integration.ID.make("lmstudio")
          yield* integrations.transform((editor) => {
            editor.update(integrationID, (integration) => {
              integration.name = "LMStudio"
            })
            editor.method.update({ integrationID, method: { type: "key" } })
          })
          yield* providers.transform((editor) => {
            editor.update(providerID, (provider) => {
              provider.name = "LMStudio"
              provider.package = "@opencode/ai/providers/openai-compatible"
              provider.integrationID = integrationID
            })
          })

          yield* addPlugin(server.url.origin)
          yield* eventually(modelState.get(providerID, Model.ID.make("local-model")), (model) => model !== undefined)
          expect(requests).toEqual([null])
          expect(yield* integrations.get(integrationID)).toBeDefined()
          expect((yield* providers.get(providerID))?.integrationID).toBeUndefined()

          yield* credentials.create({
            integrationID,
            value: Credential.Key.make({ type: "key", key: "saved-key" }),
          })
          yield* eventually(
            Effect.sync(() => requests.at(-1)),
            (authorization) => authorization === "Bearer saved-key",
          )
          yield* eventually(
            providers.get(providerID),
            (provider) => provider?.integrationID === integrationID,
          )
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )
})

function configuration(baseURL: string, apiKey: string | null) {
  return new Document({
    type: "document",
    info: decode({ providers: { lmstudio: { settings: { baseURL, apiKey } } } }),
  })
}
