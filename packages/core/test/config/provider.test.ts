import { describe, expect } from "bun:test"
import { Money } from "@opencode/schema/money"
import { Document, Info, type Entry } from "@opencode/schema/config"
import { Effect, Schema } from "effect"
import { Config } from "@opencode/core/config"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { ConfigNormalize } from "@opencode/core/config/normalize"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { ModelResolver } from "@opencode/core/model-resolver"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { AzurePlugin } from "@opencode/core/plugin/provider/azure"
import { OpenAIPlugin } from "@opencode/core/plugin/provider/openai"
import { PromptCacheKeyPlugin } from "@opencode/core/plugin/provider/prompt-cache-key"
import { XAIPlugin } from "@opencode/core/plugin/provider/xai"
import { Provider } from "@opencode/core/provider"
import { withEnv } from "../fixture/env"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "../plugin/fixture"

const it = testEffect(PluginTestLayer)

const addPlugin = Effect.fn(function* (entries: Entry[]) {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* ConfigProviderPlugin.Plugin.effect(host).pipe(Effect.provide(Config.testLayer(entries)))
})

function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error("Expected value")
  return value
}

const decode = Schema.decodeUnknownSync(Info)

describe("ConfigProviderPlugin.Plugin", () => {
  it.effect("inherits the provider compaction setting with model overrides and rejects unsupported routes", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      const providers = yield* Provider.Service
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "@opencode/ai/providers/openai/responses",
                settings: { compaction: { type: "native" } },
                models: {
                  native: {},
                  local: {
                    settings: { compaction: { type: "summary" } },
                    package: "@opencode/ai/providers/openai/chat",
                  },
                  unsupported: { package: "@opencode/ai/providers/openai/chat" },
                },
              },
              default: { package: "@opencode/ai/providers/openai/chat", models: { chat: {} } },
            },
          }),
        }),
      ])
      const native = required(yield* models.get(Provider.ID.make("custom"), Model.ID.make("native")))
      const local = required(yield* models.get(Provider.ID.make("custom"), Model.ID.make("local")))
      const unsupported = required(yield* models.get(Provider.ID.make("custom"), Model.ID.make("unsupported")))
      const defaultModel = required(yield* models.get(Provider.ID.make("default"), Model.ID.make("chat")))
      expect(native.settings?.compaction).toEqual({ type: "native" })
      expect(local.settings?.compaction).toEqual({ type: "summary" })
      expect(defaultModel.settings?.compaction).toBeUndefined()
      expect((yield* providers.get(Provider.ID.make("custom")))?.settings?.compaction).toEqual({ type: "native" })
      yield* ModelResolver.fromCatalogModel(native)
      yield* ModelResolver.fromCatalogModel(local)
      yield* ModelResolver.fromCatalogModel(defaultModel)
      expect(yield* ModelResolver.fromCatalogModel(unsupported).pipe(Effect.flip)).toMatchObject({
        _tag: "SessionRunnerModel.UnsupportedCompactionError",
        message: "Provider compaction is not supported by custom/unsupported (chat-completions)",
      })
    }),
  )

  it.effect("keeps provider and model compatibility precedence across config documents", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("proxy")
      yield* providers.transform((editor) => {
        editor.update(providerID, (provider) => {
          provider.package = "@opencode/ai/providers/openai/chat"
        })
        editor.models.update(providerID, Model.ID.make("catalog"), () => {})
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              proxy: {
                // Model-version features are model-only and are not accepted on the provider.
                compatibility: { requireFinishReason: false, supportsEffortUpdates: false },
                models: { claude: { compatibility: { supportsPromptCacheKey: true } } },
              },
            },
          }),
        }),
        new Document({
          type: "document",
          info: decode({
            providers: {
              proxy: {
                compatibility: { supportsPromptCacheKey: false },
                models: { alias: { modelID: "catalog" } },
              },
            },
          }),
        }),
      ])

      expect((yield* providers.get(providerID))?.compatibility).toEqual({
        requireFinishReason: false,
        supportsPromptCacheKey: false,
      })
      // A later provider default does not override an earlier model setting.
      expect(required(yield* models.get(providerID, Model.ID.make("claude"))).compatibility).toEqual({
        requireFinishReason: false,
        supportsPromptCacheKey: true,
      })
      // A model first defined in a later document still inherits earlier provider values.
      expect(required(yield* models.get(providerID, Model.ID.make("alias"))).compatibility).toEqual({
        requireFinishReason: false,
        supportsPromptCacheKey: false,
      })
    }),
  )

  it.effect("lets configured provider compatibility override built-in provider defaults", () =>
    Effect.gen(function* () {
      const plugin = yield* Plugin.Service
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("venice")
      yield* providers.transform((editor) => {
        editor.update(providerID, (provider) => {
          provider.package = "@opencode/ai/providers/openai-compatible"
        })
        editor.models.update(providerID, Model.ID.make("chat"), () => {})
        editor.models.update(providerID, Model.ID.make("keyed"), () => {})
      })
      yield* PromptCacheKeyPlugin.effect(yield* PluginHost.make(plugin, "test"))
      expect(required(yield* models.get(providerID, Model.ID.make("chat"))).compatibility).toEqual({
        supportsPromptCacheKey: true,
      })

      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              venice: {
                compatibility: { supportsPromptCacheKey: false },
                models: { keyed: { compatibility: { supportsPromptCacheKey: true } } },
              },
            },
          }),
        }),
      ])
      expect(required(yield* models.get(providerID, Model.ID.make("chat"))).compatibility).toEqual({
        supportsPromptCacheKey: false,
      })
      expect(required(yield* models.get(providerID, Model.ID.make("keyed"))).compatibility).toEqual({
        supportsPromptCacheKey: true,
      })
    }),
  )

  it.effect("carries a configured provider cache format to the runtime model", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              litellm: {
                package: "@opencode/ai/providers/openai-compatible",
                settings: { baseURL: "https://litellm.test/v1" },
                compatibility: { cacheFormat: "anthropic" },
                models: { "claude-sonnet-5": {} },
              },
            },
          }),
        }),
      ])

      const model = required(yield* models.get(Provider.ID.make("litellm"), Model.ID.make("claude-sonnet-5")))
      expect(model.compatibility).toEqual({ cacheFormat: "anthropic" })
      expect((yield* ModelResolver.fromCatalogModel(model)).capabilities?.cache).toMatchObject({
        explicit: { targets: ["tools", "system", "messages"] },
      })
    }),
  )

  it.effect("applies provider compatibility to every provider model with model overrides", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("proxy")
      yield* providers.transform((editor) => {
        editor.update(providerID, (provider) => {
          provider.package = "@opencode/ai/providers/openai/chat"
        })
        editor.models.update(providerID, Model.ID.make("catalog"), (model) => {
          model.compatibility = { maxTokensField: "max_tokens" }
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              proxy: {
                compatibility: { supportsPromptCacheKey: false, requireFinishReason: false },
                models: {
                  configured: { compatibility: { supportsPromptCacheKey: true } },
                },
              },
            },
          }),
        }),
      ])

      const catalog = required(yield* models.get(providerID, Model.ID.make("catalog")))
      const configured = required(yield* models.get(providerID, Model.ID.make("configured")))
      expect(catalog.compatibility).toEqual({
        maxTokensField: "max_tokens",
        supportsPromptCacheKey: false,
        requireFinishReason: false,
      })
      expect(configured.compatibility).toEqual({ supportsPromptCacheKey: true, requireFinishReason: false })
      // The OpenAI chat package enables the key by default; provider config overrides it on the runtime model.
      expect((yield* ModelResolver.fromCatalogModel(catalog)).capabilities?.cache).toMatchObject({ affinity: false })
      expect((yield* ModelResolver.fromCatalogModel(configured)).capabilities?.cache).toMatchObject({ affinity: true })
    }),
  )

  it.effect("passes configured stream usage compatibility to the runtime model", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("strict")
      yield* providers.transform((editor) => {
        editor.update(providerID, (provider) => {
          provider.package = "@opencode/ai/providers/openai-compatible"
          provider.settings = { baseURL: "https://strict.test/v1" }
        })
        editor.models.update(providerID, Model.ID.make("catalog"), () => {})
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({ providers: { strict: { compatibility: { streamUsage: false } } } }),
        }),
      ])

      const catalog = required(yield* models.get(providerID, Model.ID.make("catalog")))
      expect(catalog.compatibility).toEqual({ streamUsage: false })
      expect((yield* ModelResolver.fromCatalogModel(catalog)).capabilities?.streamUsage).toBe(false)
    }),
  )

  it.effect("keeps the provider websocket policy out of model settings", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "@opencode/ai/providers/openai/responses",
                settings: { transport: "http", timeout: 100, chunkTimeout: 200, shared: "provider" },
                models: {
                  inherited: {
                    settings: { transport: "websocket", timeout: 1, chunkTimeout: 2, model: true },
                  },
                },
              },
              default: { package: "@opencode/ai/providers/openai/responses", models: { untouched: {} } },
            },
          }),
        }),
      ])
      const inherited = required(yield* models.get(Provider.ID.make("custom"), Model.ID.make("inherited")))
      const untouched = required(yield* models.get(Provider.ID.make("default"), Model.ID.make("untouched")))
      expect((yield* providers.get(Provider.ID.make("custom")))?.settings?.transport).toBe("http")
      expect(inherited.settings).toEqual({ shared: "provider", model: true })
      expect(untouched.settings?.transport).toBeUndefined()
    }),
  )

  for (const builtin of [
    { id: "openai", model: "gpt-5.6-sol", package: "@opencode/ai/providers/openai/responses", plugin: OpenAIPlugin },
    { id: "xai", model: "grok-4.6", package: "@opencode/ai/providers/xai", plugin: XAIPlugin },
    { id: "azure", model: "gpt-5.6-sol", package: "@opencode/ai/providers/azure/responses", plugin: AzurePlugin },
    { id: "custom-azure", model: "deployment", package: "@opencode/ai/providers/azure/responses", plugin: AzurePlugin },
  ]) {
    it.live(`configured provider transport overrides ${builtin.id} defaults`, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        const models = yield* Model.Service
        const plugin = yield* Plugin.Service
        const host = yield* PluginHost.make(plugin, "test")
        const providerID = Provider.ID.make(builtin.id)
        const modelID = Model.ID.make(builtin.model)
        yield* providers.transform((editor) => {
          editor.update(providerID, (provider) => {
            provider.activation = "enabled"
            provider.package = builtin.package
          })
          editor.models.update(providerID, modelID, () => {})
        })
        yield* builtin.plugin.effect(host)
        expect((yield* providers.get(providerID))?.settings?.transport).toBe("websocket")
        expect((yield* models.get(providerID, modelID))?.settings?.transport).toBeUndefined()

        yield* addPlugin([
          new Document({
            type: "document",
            info: decode({
              providers: {
                [builtin.id]: {
                  settings: { transport: "http" },
                  models: { override: { modelID: builtin.model } },
                },
              },
            }),
          }),
        ])

        expect((yield* providers.get(providerID))?.settings?.transport).toBe("http")
        expect((yield* models.get(providerID, modelID))?.settings?.transport).toBeUndefined()
        expect((yield* models.get(providerID, Model.ID.make("override")))?.settings?.transport).toBeUndefined()
      }),
    )
  }

  it.effect("adds key auth for custom providers without env credentials", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const entries = [
        new Document({
          type: "document",
          info: decode({
            providers: {
              litellm: {
                package: "aisdk:@ai-sdk/openai-compatible",
                models: { chat: {} },
              },
            },
          }),
        }),
      ]

      yield* addPlugin(entries)

      expect(yield* integrations.get(Integration.ID.make("litellm"))).toMatchObject({
        id: "litellm",
        name: "litellm",
        methods: [{ type: "key", label: "Manually enter API Key" }],
      })
    }),
  )

  it.effect("defaults custom model metadata", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      const providerID = Provider.ID.make("custom")
      const modelID = Model.ID.make("chat")
      const entries = [
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "aisdk:@ai-sdk/openai-compatible",
                models: { chat: {} },
              },
            },
          }),
        }),
      ]

      yield* addPlugin(entries)

      const model = required(yield* models.get(providerID, modelID))
      expect(model.capabilities).toEqual({ tools: true, input: ["text", "image"], output: ["text"] })
      expect(model.limit).toEqual({ context: 200_000, output: 32_000 })
    }),
  )

  it.effect("lists a custom model by its configured type and an untyped one as chat", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      const entries = [
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "aisdk:@ai-sdk/openai-compatible",
                models: { chat: {}, painter: { type: "image" } },
              },
            },
          }),
        }),
      ]

      yield* addPlugin(entries)

      expect((yield* models.available()).map((model) => model.id)).toEqual([Model.ID.make("chat")])
      expect((yield* models.available(["image"])).map((model) => model.id)).toEqual([Model.ID.make("painter")])
      expect(yield* models.get(Provider.ID.make("custom"), Model.ID.make("painter"))).toBeUndefined()
    }),
  )

  it.effect("lets config change a catalog model's type and keeps it when unset", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("custom")
      const retypedID = Model.ID.make("retyped")
      const keptID = Model.ID.make("kept")
      yield* providers.transform((editor) => {
        editor.models.update(providerID, retypedID, () => {})
        editor.models.update(providerID, keptID, (model) => {
          model.type = "decision"
        })
      })
      const entries = [
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "aisdk:@ai-sdk/openai-compatible",
                models: { retyped: { type: "image" }, kept: { name: "Kept" } },
              },
            },
          }),
        }),
      ]

      yield* addPlugin(entries)

      expect(yield* models.available()).toEqual([])
      expect((yield* models.available(["image"])).map((model) => model.id)).toEqual([retypedID])
      expect((yield* models.available(["decision"])).map((model) => [model.id, model.name])).toEqual([[keptID, "Kept"]])
    }),
  )

  it.effect("preserves catalog capabilities unless config overrides them", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("custom")
      const inheritedID = Model.ID.make("inherited")
      const overriddenID = Model.ID.make("overridden")
      yield* providers.transform((editor) => {
        editor.models.update(providerID, inheritedID, (model) => {
          model.capabilities = { tools: false, input: ["text"], output: ["text"] }
        })
        editor.models.update(providerID, overriddenID, (model) => {
          model.capabilities = { tools: false, input: ["text"], output: ["text"] }
        })
      })
      const entries = [
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "aisdk:@ai-sdk/openai-compatible",
                models: {
                  inherited: { name: "Inherited" },
                  overridden: {
                    capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
                  },
                },
              },
            },
          }),
        }),
      ]

      yield* addPlugin(entries)

      expect((yield* models.get(providerID, inheritedID))?.capabilities).toEqual({
        tools: false,
        input: ["text"],
        output: ["text"],
      })
      expect((yield* models.get(providerID, overriddenID))?.capabilities).toEqual({
        tools: true,
        input: ["text", "image"],
        output: ["text"],
      })
    }),
  )

  it.effect("merges partial config capabilities onto the base model's existing fields", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("custom")
      const modelID = Model.ID.make("partial")
      yield* providers.transform((editor) => {
        editor.models.update(providerID, modelID, (model) => {
          model.capabilities = { tools: false, input: ["text"], output: ["text"] }
        })
      })
      const entries = [
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "aisdk:@ai-sdk/openai-compatible",
                models: { partial: { capabilities: { input: ["text", "image"] } } },
              },
            },
          }),
        }),
      ]

      yield* addPlugin(entries)

      expect((yield* models.get(providerID, modelID))?.capabilities).toEqual({
        tools: false,
        input: ["text", "image"],
        output: ["text"],
      })
    }),
  )

  it.effect("resolves a config model with only input/output capabilities using default tools", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      const providerID = Provider.ID.make("custom")
      const modelID = Model.ID.make("demo")
      const entries = [
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "aisdk:@ai-sdk/openai-compatible",
                models: { demo: { name: "Demo", capabilities: { input: ["text"], output: ["text"] } } },
              },
            },
          }),
        }),
      ]

      yield* addPlugin(entries)

      expect((yield* models.get(providerID, modelID))?.capabilities).toEqual({
        tools: true,
        input: ["text"],
        output: ["text"],
      })
    }),
  )

  for (const scenario of [
    { name: "omitted capabilities", legacy: {}, overrides: {} },
    {
      name: "input-only modalities",
      legacy: { modalities: { input: ["text", "image", "pdf"] } },
      overrides: { input: ["text", "image", "pdf"] },
    },
    { name: "disabled tools", legacy: { tool_call: false }, overrides: { tools: false } },
    {
      name: "explicit empty modalities",
      legacy: { modalities: { input: [], output: [] } },
      overrides: { input: [], output: [] },
    },
    {
      name: "fully specified capabilities",
      legacy: { tool_call: false, modalities: { input: ["audio"], output: ["text"] } },
      overrides: { tools: false, input: ["audio"], output: ["text"] },
    },
  ]) {
    it.effect(`uses native model defaults for migrated ${scenario.name}`, () =>
      Effect.gen(function* () {
        const models = yield* Model.Service
        const providerID = Provider.ID.make("custom")
        const result = ConfigNormalize.normalize({ provider: { custom: { models: { migrated: scenario.legacy } } } })
        if (result.type !== "normalized") throw new Error("Expected normalized config")
        expect(result.diagnostics).toEqual([])

        yield* addPlugin([
          new Document({
            type: "document",
            info: decode({ providers: { custom: { models: { native: {} } } } }),
          }),
          new Document({ type: "document", info: decode(result.encoded) }),
        ])

        const native = required(yield* models.get(providerID, Model.ID.make("native")))
        const migrated = required(yield* models.get(providerID, Model.ID.make("migrated")))
        expect(migrated).toEqual({
          ...native,
          id: migrated.id,
          modelID: migrated.id,
          name: migrated.id,
          capabilities: { ...native.capabilities, ...scenario.overrides },
        })
      }),
    )
  }

  for (const scenario of [
    {
      name: "provider package and request defaults",
      legacy: {
        npm: "@ai-sdk/openai",
        api: "https://proxy.example/v1",
        options: { headers: { "x-provider": "default" }, body: { store: false } },
        models: { chat: {} },
      },
      native: {
        package: "aisdk:@ai-sdk/openai",
        settings: { baseURL: "https://proxy.example/v1" },
        headers: { "x-provider": "default" },
        body: { store: false },
        models: { chat: {} },
      },
    },
    {
      name: "provider baseURL alongside api",
      legacy: { api: "openai", options: { baseURL: "http://127.0.0.1:4000/v1" }, models: { chat: {} } },
      native: { settings: { baseURL: "http://127.0.0.1:4000/v1" }, models: { chat: {} } },
    },
    {
      name: "empty provider baseURL falls back to api",
      legacy: { api: "http://127.0.0.1:4000/v1", options: { baseURL: "" }, models: { chat: {} } },
      native: { settings: { baseURL: "http://127.0.0.1:4000/v1" }, models: { chat: {} } },
    },
    {
      name: "model package, limits, costs, and variant overrides",
      legacy: {
        npm: "@ai-sdk/openai",
        api: "https://proxy.example/v1",
        models: {
          chat: {
            id: "vendor/chat",
            name: "Custom chat",
            provider: { npm: "@ai-sdk/anthropic", api: "https://model.example/v1" },
            limit: { context: 100000, input: 80000, output: 16000 },
            cost: { input: 1, output: 2, cache_read: 0.1, cache_write: 0.2 },
            options: { temperature: 0.2 },
            variants: { high: { effort: "high" } },
          },
        },
      },
      native: {
        package: "aisdk:@ai-sdk/openai",
        settings: { baseURL: "https://proxy.example/v1" },
        models: {
          chat: {
            modelID: "vendor/chat",
            name: "Custom chat",
            package: "aisdk:@ai-sdk/anthropic",
            settings: { baseURL: "https://model.example/v1", temperature: 0.2 },
            limit: { context: 100000, input: 80000, output: 16000 },
            cost: { input: 1, output: 2, cache: { read: 0.1, write: 0.2 } },
            variants: [{ id: "high", settings: { effort: "high" } }],
          },
        },
      },
    },
    {
      name: "built-in provider routes",
      legacy: {
        npm: "@opencode/ai/providers/google-vertex",
        options: { project: "my-project", location: "europe-west4" },
        models: {
          chat: { provider: { npm: "@opencode-ai/ai/providers/google-vertex/mistral" } },
        },
      },
      native: {
        package: "@opencode/ai/providers/google-vertex",
        settings: { project: "my-project", location: "europe-west4" },
        models: { chat: { package: "@opencode/ai/providers/google-vertex/mistral" } },
      },
    },
    {
      name: "zero costs and omitted cache costs",
      legacy: { models: { chat: { cost: { input: 0, output: 0 } } } },
      native: { models: { chat: { cost: { input: 0, output: 0 } } } },
    },
    {
      name: "context-only limits",
      legacy: { models: { chat: { limit: { context: 1000000 } } } },
      native: { models: { chat: { limit: { context: 1000000 } } } },
    },
  ]) {
    it.effect(`matches native configuration for migrated ${scenario.name}`, () =>
      Effect.gen(function* () {
        const models = yield* Model.Service
        const result = ConfigNormalize.normalize({ provider: { legacy: scenario.legacy } })
        if (result.type !== "normalized") throw new Error("Expected normalized config")
        expect(result.diagnostics).toEqual([])

        yield* addPlugin([
          new Document({ type: "document", info: decode({ providers: { native: scenario.native } }) }),
          new Document({ type: "document", info: decode(result.encoded) }),
        ])

        const native = required(yield* models.get(Provider.ID.make("native"), Model.ID.make("chat")))
        const migrated = required(yield* models.get(Provider.ID.make("legacy"), Model.ID.make("chat")))
        expect({ ...migrated, providerID: native.providerID }).toEqual(native)
        for (const variant of native.variants) {
          const expected = yield* ModelResolver.withVariant(native, variant.id)
          const actual = yield* ModelResolver.withVariant(migrated, variant.id)
          expect({ ...actual, providerID: expected.providerID }).toEqual(expected)
        }
      }),
    )
  }

  it.effect("preserves existing catalog metadata when migrated fields are omitted", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("custom")
      const modelID = Model.ID.make("chat")
      yield* providers.transform((editor) => {
        editor.models.update(providerID, modelID, (model) => {
          model.package = "aisdk:@ai-sdk/anthropic"
          model.settings = { baseURL: "https://catalog.example/v1" }
          model.capabilities = { tools: false, input: ["audio"], output: ["audio"] }
          model.limit = { context: 100000, input: 80000, output: 16000 }
          model.cost = [
            {
              input: Money.USDPerMillionTokens.make(1),
              output: Money.USDPerMillionTokens.make(2),
              cache: { read: Money.USDPerMillionTokens.zero, write: Money.USDPerMillionTokens.zero },
            },
          ]
          model.variants = [{ id: Model.VariantID.make("high"), settings: { effort: "high" } }]
        })
      })
      const before = required(yield* models.get(providerID, modelID))
      const result = ConfigNormalize.normalize({ provider: { custom: { models: { chat: {} } } } })
      if (result.type !== "normalized") throw new Error("Expected normalized config")
      expect(result.diagnostics).toEqual([])
      yield* addPlugin([new Document({ type: "document", info: decode(result.encoded) })])
      expect(yield* models.get(providerID, modelID)).toEqual(before)
    }),
  )

  it.effect("keeps catalog capabilities that a migrated override omits", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("custom")
      const modelID = Model.ID.make("chat")
      yield* providers.transform((editor) => {
        editor.models.update(providerID, modelID, (model) => {
          model.capabilities = { tools: false, input: ["audio"], output: ["audio"] }
        })
      })
      const result = ConfigNormalize.normalize({ provider: { custom: { models: { chat: { tool_call: true } } } } })
      if (result.type !== "normalized") throw new Error("Expected normalized config")
      yield* addPlugin([new Document({ type: "document", info: decode(result.encoded) })])
      expect((yield* models.get(providerID, modelID))?.capabilities).toEqual({
        tools: true,
        input: ["audio"],
        output: ["audio"],
      })
    }),
  )

  it.effect("lets a configured provider baseURL override catalog model baseURLs", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("gateway")
      yield* providers.transform((editor) => {
        for (const id of ["chat", "pinned"])
          editor.models.update(providerID, Model.ID.make(id), (model) => {
            model.settings = { baseURL: "https://catalog.example/v1" }
          })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              gateway: {
                settings: { baseURL: "http://127.0.0.1:17322" },
                models: { pinned: { settings: { baseURL: "http://127.0.0.1:9000" } } },
              },
            },
          }),
        }),
      ])

      const baseURL = (id: string) =>
        models.get(providerID, Model.ID.make(id)).pipe(Effect.map((model) => required(model).settings?.baseURL))
      expect(yield* baseURL("chat")).toBe("http://127.0.0.1:17322")
      expect(yield* baseURL("pinned")).toBe("http://127.0.0.1:9000")
    }),
  )

  it.effect("generates variants after rewriting a configured model package", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "aisdk:@ai-sdk/openai",
                models: {
                  claude: {
                    modelID: "claude-opus-4-8",
                    package: "aisdk:@ai-sdk/anthropic",
                  },
                },
              },
            },
          }),
        }),
      ])

      const model = required(yield* models.get(Provider.ID.make("custom"), Model.ID.make("claude")))
      expect(model.package).toBe("@opencode/ai/providers/anthropic")
      expect(model.variants.map((variant) => variant.id)).toEqual([
        Model.VariantID.make("low"),
        Model.VariantID.make("medium"),
        Model.VariantID.make("high"),
        Model.VariantID.make("xhigh"),
        Model.VariantID.make("max"),
      ])
    }),
  )

  it.effect("preserves plugin-supplied variants on custom models when config omits variants", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      const customID = Provider.ID.make("custom")
      const perModelID = Provider.ID.make("per-model")
      const customTiers = ["none", "low", "medium", "xhigh"].map((id) => ({
        id: Model.VariantID.make(id),
        settings: { reasoningEffort: id },
      }))
      yield* models.transform((editor) => {
        for (const id of ["plain", "same-package"])
          editor.update(customID, Model.ID.make(id), (model) => {
            model.variants = structuredClone(customTiers)
          })
        editor.update(perModelID, Model.ID.make("only-model-package"), (model) => {
          model.variants = structuredClone(customTiers)
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "aisdk:@ai-sdk/openai-compatible",
                models: {
                  plain: { name: "Plain" },
                  "same-package": { package: "aisdk:@ai-sdk/openai-compatible" },
                },
              },
              "per-model": {
                models: {
                  "only-model-package": { package: "aisdk:@ai-sdk/openai-compatible" },
                },
              },
            },
          }),
        }),
      ])

      const ids = (providerID: Provider.ID, id: string) =>
        models
          .get(providerID, Model.ID.make(id))
          .pipe(Effect.map((model) => required(model).variants.map((variant) => variant.id)))
      const expected = customTiers.map((variant) => variant.id)
      expect(yield* ids(customID, "plain")).toEqual(expected)
      expect(yield* ids(customID, "same-package")).toEqual(expected)
      expect(yield* ids(perModelID, "only-model-package")).toEqual(expected)
    }),
  )

  it.effect("respells inherited variants when config moves a catalog model to another package", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("bedrock")
      const modelID = Model.ID.make("anthropic.claude-opus-5-5")
      yield* providers.transform((editor) => {
        editor.models.update(providerID, modelID, (model) => {
          model.package = "@opencode/ai/providers/amazon-bedrock"
          model.variants = [
            {
              id: Model.VariantID.make("high"),
              body: { additionalModelRequestFields: { output_config: { effort: "high" } } },
            },
          ]
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              bedrock: { models: { [modelID]: { package: "@opencode/ai/providers/amazon-bedrock/mantle" } } },
            },
          }),
        }),
      ])

      const model = required(yield* models.get(providerID, modelID))
      expect(model.package).toBe("@opencode/ai/providers/amazon-bedrock/mantle/messages")
      expect(model.variants.find((variant) => variant.id === "high")).toEqual({
        id: Model.VariantID.make("high"),
        settings: { effort: "high", thinking: { type: "adaptive", display: "summarized" } },
      })
    }),
  )

  it.effect("respells listed and unlisted catalog variants when a provider-level package override changes them", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("google")
      const listed = Model.ID.make("gemini-listed")
      const unlisted = Model.ID.make("gemini-title")
      const toggleOnly = Model.ID.make("gemini-toggle")
      const interactions = (id: string) => ({
        id: Model.VariantID.make(id),
        settings: { thinkingLevel: id, thinkingSummaries: "auto" },
      })
      yield* providers.transform((editor) => {
        editor.update(providerID, (provider) => {
          provider.package = "@opencode/ai/providers/google/interactions"
        })
        editor.models.update(providerID, listed, (model) => {
          model.variants = ["minimal", "low", "high", "xhigh"].map(interactions)
        })
        editor.models.update(providerID, unlisted, (model) => {
          model.variants = ["minimal", "low", "high"].map(interactions)
        })
        editor.models.update(providerID, toggleOnly, (model) => {
          model.variants = [
            { id: Model.VariantID.make("none"), settings: { thinkingLevel: "minimal" } },
            { id: Model.VariantID.make("thinking"), settings: { thinkingLevel: "high", thinkingSummaries: "auto" } },
          ]
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              google: { package: "@opencode/ai/providers/google", models: { [listed]: { name: "Listed" } } },
            },
          }),
        }),
      ])

      const gemini = (id: string) => ({
        id: Model.VariantID.make(id),
        settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: id } },
      })
      expect(required(yield* models.get(providerID, listed)).variants).toEqual(
        ["minimal", "low", "high", "xhigh"].map(gemini),
      )
      expect(required(yield* models.get(providerID, unlisted)).variants).toEqual(["minimal", "low", "high"].map(gemini))
      expect(required(yield* models.get(providerID, toggleOnly)).variants).toEqual([
        {
          id: Model.VariantID.make("none"),
          settings: { thinkingConfig: { includeThoughts: false, thinkingBudget: 0 } },
        },
        {
          id: Model.VariantID.make("thinking"),
          settings: { thinkingConfig: { includeThoughts: true, thinkingBudget: -1 } },
        },
      ])
    }),
  )

  it.effect("respells variants on a custom canonical provider with an overridden package", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const googleID = Provider.ID.make("google")
      const gatewayID = Provider.ID.make("gateway-google")
      const existingGatewayID = Provider.ID.make("existing-gateway")
      const listed = Model.ID.make("gemini-listed")
      const alias = Model.ID.make("gemini-alias")
      const unlisted = Model.ID.make("gemini-unlisted")
      const seeded = Model.ID.make("gemini-seeded")
      const interactions = (id: string) => ({
        id: Model.VariantID.make(id),
        settings: { thinkingLevel: id, thinkingSummaries: "auto" },
      })
      yield* providers.transform((editor) => {
        editor.update(googleID, (provider) => {
          provider.package = "@opencode/ai/providers/google/interactions"
        })
        for (const id of [listed, unlisted])
          editor.models.update(googleID, id, (model) => {
            model.variants = ["minimal", "low", "high", "xhigh"].map(interactions)
          })
        editor.update(existingGatewayID, (provider) => {
          provider.canonical = googleID
          provider.package = "@opencode/ai/providers/google/interactions"
        })
        editor.models.update(existingGatewayID, seeded, (model) => {
          model.variants = ["low", "high"].map(interactions)
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              // Overriding `google` first must not hide its pre-config package from `gateway-google`.
              google: { package: "@opencode/ai/providers/google" },
              [gatewayID]: {
                canonical: "google",
                package: "@opencode/ai/providers/google",
                models: {
                  [listed]: { settings: { temperature: 0.4 } },
                  [alias]: { modelID: listed, settings: { temperature: 0.2 } },
                },
              },
              [existingGatewayID]: { package: "@opencode/ai/providers/google" },
            },
          }),
        }),
      ])

      const gemini = (id: string) => ({
        id: Model.VariantID.make(id),
        settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: id } },
      })
      const gatewayListed = required(yield* models.get(gatewayID, listed))
      expect(gatewayListed.settings).toEqual({ temperature: 0.4 })
      expect(gatewayListed.variants).toEqual(["minimal", "low", "high", "xhigh"].map(gemini))
      const gatewayAlias = required(yield* models.get(gatewayID, alias))
      expect(gatewayAlias.settings).toEqual({ temperature: 0.2 })
      expect(gatewayAlias.variants).toEqual(["minimal", "low", "high", "xhigh"].map(gemini))
      // `canonical` providers only copy models explicitly listed in config, not the source's unlisted catalog.
      expect(yield* models.get(gatewayID, unlisted)).toBeUndefined()
      // Pre-existing unlisted models on a canonical provider are still respelled when its package changes.
      expect(required(yield* models.get(existingGatewayID, seeded)).variants).toEqual(["low", "high"].map(gemini))
    }),
  )

  it.effect("respells inherited variants before merging partial config.variants overrides", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("google")
      const single = Model.ID.make("gemini-single")
      const layered = Model.ID.make("gemini-layered")
      const interactions = (id: string) => ({
        id: Model.VariantID.make(id),
        settings: { thinkingLevel: id, thinkingSummaries: "auto" },
      })
      yield* providers.transform((editor) => {
        editor.update(providerID, (provider) => {
          provider.package = "@opencode/ai/providers/google/interactions"
        })
        for (const id of [single, layered])
          editor.models.update(providerID, id, (model) => {
            model.variants = ["minimal", "low", "high"].map(interactions)
          })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              google: {
                models: {
                  [layered]: {
                    variants: [{ id: "high", headers: { "x-layer": "one" } }],
                  },
                },
              },
            },
          }),
        }),
        new Document({
          type: "document",
          info: decode({
            providers: {
              google: {
                package: "@opencode/ai/providers/google",
                models: {
                  [single]: {
                    variants: [
                      {
                        id: "high",
                        settings: { thinkingConfig: { includeThoughts: false }, temperature: 0.2 },
                        headers: { "x-tier": "high" },
                      },
                      { id: "custom", settings: { temperature: 0.1 } },
                    ],
                  },
                },
              },
            },
          }),
        }),
      ])

      const gemini = (id: string) => ({
        id: Model.VariantID.make(id),
        settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: id } },
      })
      expect(required(yield* models.get(providerID, single)).variants).toEqual([
        gemini("minimal"),
        gemini("low"),
        {
          id: Model.VariantID.make("high"),
          settings: { thinkingConfig: { includeThoughts: false, thinkingLevel: "high" }, temperature: 0.2 },
          headers: { "x-tier": "high" },
        },
        { id: Model.VariantID.make("custom"), settings: { temperature: 0.1 } },
      ])
      expect(required(yield* models.get(providerID, layered)).variants).toEqual([
        gemini("minimal"),
        gemini("low"),
        { ...gemini("high"), headers: { "x-layer": "one" } },
      ])
    }),
  )

  it.effect("leaves models with their own explicit model.package untouched when only provider.package changes", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("google")
      const unlistedPinned = Model.ID.make("gemini-unlisted-pinned")
      const listedPinned = Model.ID.make("gemini-listed-pinned")
      const configPinned = Model.ID.make("gemini-config-pinned")
      const interactions = [
        { id: Model.VariantID.make("high"), settings: { thinkingLevel: "high", thinkingSummaries: "auto" } },
      ]
      const openai = [{ id: Model.VariantID.make("high"), settings: { reasoningEffort: "high" } }]
      yield* providers.transform((editor) => {
        editor.update(providerID, (provider) => {
          provider.package = "@opencode/ai/providers/google/interactions"
        })
        editor.models.update(providerID, unlistedPinned, (model) => {
          model.package = "@opencode/ai/providers/openai-compatible"
          model.variants = structuredClone(openai)
        })
        editor.models.update(providerID, listedPinned, (model) => {
          model.package = "@opencode/ai/providers/openai-compatible"
          model.variants = structuredClone(openai)
        })
        editor.models.update(providerID, configPinned, (model) => {
          model.variants = structuredClone(interactions)
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              google: {
                package: "@opencode/ai/providers/google",
                models: {
                  [listedPinned]: { name: "Still OpenAI Compatible" },
                  [configPinned]: { package: "@opencode/ai/providers/google/interactions" },
                },
              },
            },
          }),
        }),
      ])

      expect(required(yield* models.get(providerID, unlistedPinned)).variants).toEqual(openai)
      expect(required(yield* models.get(providerID, listedPinned)).variants).toEqual(openai)
      expect(required(yield* models.get(providerID, configPinned)).variants).toEqual(interactions)
    }),
  )

  it.effect("respells variants in reverse from generate-content to interactions", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("google")
      const modelID = Model.ID.make("gemini-effort")
      const toggleID = Model.ID.make("gemini-toggle")
      const gemini = (id: string) => ({
        id: Model.VariantID.make(id),
        settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: id } },
      })
      yield* providers.transform((editor) => {
        editor.update(providerID, (provider) => {
          provider.package = "@opencode/ai/providers/google"
        })
        editor.models.update(providerID, modelID, (model) => {
          model.variants = ["minimal", "low", "high", "xhigh"].map(gemini)
        })
        editor.models.update(providerID, toggleID, (model) => {
          model.variants = [
            {
              id: Model.VariantID.make("none"),
              settings: { thinkingConfig: { includeThoughts: false, thinkingBudget: 0 } },
            },
            {
              id: Model.VariantID.make("thinking"),
              settings: { thinkingConfig: { includeThoughts: true, thinkingBudget: -1 } },
            },
          ]
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              google: { package: "@opencode/ai/providers/google/interactions" },
            },
          }),
        }),
      ])

      expect(required(yield* models.get(providerID, modelID)).variants).toEqual(
        ["minimal", "low", "high", "xhigh"].map((id) => ({
          id: Model.VariantID.make(id),
          settings: { thinkingLevel: id, thinkingSummaries: "auto" },
        })),
      )
      expect(required(yield* models.get(providerID, toggleID)).variants).toEqual([
        { id: Model.VariantID.make("none"), settings: { thinkingLevel: "minimal" } },
        { id: Model.VariantID.make("thinking"), settings: { thinkingLevel: "high", thinkingSummaries: "auto" } },
      ])
    }),
  )

  it.effect("preserves budget-based and custom variants instead of coercing them into effort levels", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const googleID = Provider.ID.make("google")
      const anthropicID = Provider.ID.make("anthropic")
      const geminiBudgetID = Model.ID.make("gemini-budget")
      const geminiMixedID = Model.ID.make("gemini-mixed")
      const claudeBudgetID = Model.ID.make("claude-budget")
      const geminiBudget = [
        {
          id: Model.VariantID.make("none"),
          settings: { thinkingConfig: { includeThoughts: false, thinkingBudget: 0 } },
        },
        {
          id: Model.VariantID.make("high"),
          settings: { thinkingConfig: { includeThoughts: true, thinkingBudget: 8192 } },
        },
        {
          id: Model.VariantID.make("max"),
          settings: { thinkingConfig: { includeThoughts: true, thinkingBudget: 16384 } },
        },
      ]
      const claudeBudget = [
        { id: Model.VariantID.make("high"), settings: { thinking: { type: "enabled", budgetTokens: 16_000 } } },
        { id: Model.VariantID.make("max"), settings: { thinking: { type: "enabled", budgetTokens: 31_999 } } },
      ]
      const customVariant = { id: Model.VariantID.make("high"), settings: { customMode: "strict" } }
      yield* providers.transform((editor) => {
        editor.update(googleID, (provider) => {
          provider.package = "@opencode/ai/providers/google"
        })
        editor.models.update(googleID, geminiBudgetID, (model) => {
          model.variants = structuredClone(geminiBudget)
        })
        editor.models.update(googleID, geminiMixedID, (model) => {
          model.variants = [
            {
              id: Model.VariantID.make("low"),
              settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "low" } },
            },
            structuredClone(customVariant),
          ]
        })
        editor.update(anthropicID, (provider) => {
          provider.package = "@opencode/ai/providers/anthropic"
        })
        editor.models.update(anthropicID, claudeBudgetID, (model) => {
          model.variants = structuredClone(claudeBudget)
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              google: { package: "@opencode/ai/providers/google/interactions" },
              anthropic: { package: "@opencode/ai/providers/openai-compatible" },
            },
          }),
        }),
      ])

      expect(required(yield* models.get(googleID, geminiBudgetID)).variants).toEqual(geminiBudget)
      expect(required(yield* models.get(googleID, geminiMixedID)).variants).toEqual([
        { id: Model.VariantID.make("low"), settings: { thinkingLevel: "low", thinkingSummaries: "auto" } },
        customVariant,
      ])
      expect(required(yield* models.get(anthropicID, claudeBudgetID)).variants).toEqual(claudeBudget)
    }),
  )

  it.effect("treats an unchanged effective provider.package as a strict no-op", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("google")
      const aliasProviderID = Provider.ID.make("google-gen")
      const listed = Model.ID.make("gemini-listed")
      const unlisted = Model.ID.make("gemini-unlisted")
      // Use reasoning defaults `respell` would overwrite (`"auto"` / `true`) to verify it does not run.
      const sentinel = [
        {
          id: Model.VariantID.make("high"),
          settings: { thinkingLevel: "high", thinkingSummaries: "none", sentinel: true },
        },
      ]
      const genSentinel = [
        {
          id: Model.VariantID.make("high"),
          settings: { thinkingConfig: { includeThoughts: false, thinkingLevel: "high" }, sentinel: true },
        },
      ]
      yield* providers.transform((editor) => {
        editor.update(providerID, (provider) => {
          provider.package = "@opencode/ai/providers/google/interactions"
        })
        for (const id of [listed, unlisted])
          editor.models.update(providerID, id, (model) => {
            model.variants = structuredClone(sentinel)
          })
        editor.update(aliasProviderID, (provider) => {
          provider.package = "@opencode/ai/providers/google"
        })
        editor.models.update(aliasProviderID, unlisted, (model) => {
          model.variants = structuredClone(genSentinel)
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              google: {
                package: "@opencode/ai/providers/google/interactions",
                models: { [listed]: { name: "Same" } },
              },
              [aliasProviderID]: {
                // Normalizes to `@opencode/ai/providers/google`, matching the existing package.
                package: "aisdk:@ai-sdk/google",
              },
            },
          }),
        }),
      ])

      expect(required(yield* models.get(providerID, listed)).variants).toEqual(sentinel)
      expect(required(yield* models.get(providerID, unlisted)).variants).toEqual(sentinel)
      expect(required(yield* models.get(aliasProviderID, unlisted)).variants).toEqual(genSentinel)
    }),
  )

  it.effect("respells pre-existing listed models absent from their canonical source", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const googleID = Provider.ID.make("google")
      const gatewayID = Provider.ID.make("gateway-google")
      const promotedID = Provider.ID.make("promoted-google")
      const gatewayOnly = Model.ID.make("gemini-gateway-only")
      const gatewayPinned = Model.ID.make("gemini-gateway-pinned")
      const localOnly = Model.ID.make("gemini-local-only")
      const interactions = (id: string) => ({
        id: Model.VariantID.make(id),
        settings: { thinkingLevel: id, thinkingSummaries: "auto" },
      })
      const openai = [{ id: Model.VariantID.make("high"), settings: { reasoningEffort: "high" } }]
      yield* providers.transform((editor) => {
        editor.update(googleID, (provider) => {
          provider.package = "@opencode/ai/providers/google/interactions"
        })
        editor.update(gatewayID, (provider) => {
          provider.canonical = googleID
          provider.package = "@opencode/ai/providers/google/interactions"
        })
        editor.models.update(gatewayID, gatewayOnly, (model) => {
          model.variants = ["low", "high"].map(interactions)
        })
        editor.models.update(gatewayID, gatewayPinned, (model) => {
          model.package = "@opencode/ai/providers/openai-compatible"
          model.variants = structuredClone(openai)
        })
        editor.update(promotedID, (provider) => {
          provider.package = "@opencode/ai/providers/google/interactions"
        })
        editor.models.update(promotedID, localOnly, (model) => {
          model.variants = ["low", "high"].map(interactions)
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              [gatewayID]: {
                package: "@opencode/ai/providers/google",
                models: {
                  [gatewayOnly]: { name: "Gateway Only" },
                  [gatewayPinned]: { name: "Gateway Pinned" },
                },
              },
              [promotedID]: {
                canonical: "google",
                package: "@opencode/ai/providers/google",
                models: { [localOnly]: { name: "Local Only" } },
              },
            },
          }),
        }),
      ])

      const gemini = (id: string) => ({
        id: Model.VariantID.make(id),
        settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: id } },
      })
      expect(required(yield* models.get(gatewayID, gatewayOnly)).variants).toEqual(["low", "high"].map(gemini))
      expect(required(yield* models.get(gatewayID, gatewayPinned)).variants).toEqual(openai)
      expect(required(yield* models.get(promotedID, localOnly)).variants).toEqual(["low", "high"].map(gemini))
    }),
  )

  it.effect("preserves unrelated custom settings, body fields, and headers when respelling variants", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const googleID = Provider.ID.make("google")
      const openaiID = Provider.ID.make("openai")
      const bedrockID = Provider.ID.make("bedrock")
      const googleModel = Model.ID.make("gemini-custom-fields")
      const openaiModel = Model.ID.make("responses-custom-fields")
      const bedrockModel = Model.ID.make("bedrock-custom-fields")
      yield* providers.transform((editor) => {
        editor.update(googleID, (provider) => {
          provider.package = "@opencode/ai/providers/google/interactions"
        })
        editor.models.update(googleID, googleModel, (model) => {
          model.variants = [
            {
              id: Model.VariantID.make("high"),
              settings: {
                thinkingLevel: "high",
                thinkingSummaries: "auto",
                maxOutputTokens: 4096,
                temperature: 0.2,
                topP: 0.9,
              },
              body: { user: "u-1", top_p: 0.9, thinking: { type: "enabled" } },
              headers: { "x-custom": "1" },
            },
          ]
        })
        editor.update(openaiID, (provider) => {
          provider.package = "@opencode/ai/providers/openai"
        })
        editor.models.update(openaiID, openaiModel, (model) => {
          model.variants = [
            {
              id: Model.VariantID.make("low"),
              settings: {
                reasoningEffort: "low",
                reasoningSummary: "auto",
                include: ["reasoning.encrypted_content"],
              },
            },
            {
              id: Model.VariantID.make("high"),
              settings: {
                reasoningEffort: "high",
                reasoningSummary: "auto",
                include: ["reasoning.encrypted_content", "custom.item"],
                temperature: 0.4,
              },
            },
          ]
        })
        editor.update(bedrockID, (provider) => {
          provider.package = "@opencode/ai/providers/amazon-bedrock"
        })
        editor.models.update(bedrockID, bedrockModel, (model) => {
          model.variants = [
            {
              id: Model.VariantID.make("high"),
              body: {
                additionalModelRequestFields: {
                  output_config: { effort: "high", format: "json" },
                  customFlag: true,
                },
              },
            },
          ]
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              [googleID]: { package: "@opencode/ai/providers/google" },
              [openaiID]: { package: "@opencode/ai/providers/google" },
              [bedrockID]: { package: "@opencode/ai/providers/google" },
            },
          }),
        }),
      ])

      expect(required(yield* models.get(googleID, googleModel)).variants).toEqual([
        {
          id: Model.VariantID.make("high"),
          settings: {
            maxOutputTokens: 4096,
            temperature: 0.2,
            topP: 0.9,
            thinkingConfig: { includeThoughts: true, thinkingLevel: "high" },
          },
          headers: { "x-custom": "1" },
          body: { user: "u-1", top_p: 0.9 },
        },
      ])
      expect(required(yield* models.get(openaiID, openaiModel)).variants).toEqual([
        {
          id: Model.VariantID.make("low"),
          settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "low" } },
        },
        {
          id: Model.VariantID.make("high"),
          settings: {
            include: ["custom.item"],
            temperature: 0.4,
            thinkingConfig: { includeThoughts: true, thinkingLevel: "high" },
          },
        },
      ])
      expect(required(yield* models.get(bedrockID, bedrockModel)).variants).toEqual([
        {
          id: Model.VariantID.make("high"),
          settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "high" } },
          body: {
            additionalModelRequestFields: {
              output_config: { format: "json" },
              customFlag: true,
            },
          },
        },
      ])
    }),
  )

  it.effect("preserves custom keys inside nested reasoning objects and unions settings.include on respell", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const googleID = Provider.ID.make("google-gen")
      const anthropicID = Provider.ID.make("anthropic-custom")
      const openaiID = Provider.ID.make("openai-responses")
      const googleModel = Model.ID.make("gemini-nested")
      const anthropicModel = Model.ID.make("claude-nested")
      const openaiModel = Model.ID.make("responses-include")
      yield* providers.transform((editor) => {
        editor.update(googleID, (provider) => {
          provider.package = "@opencode/ai/providers/google"
        })
        editor.models.update(googleID, googleModel, (model) => {
          model.variants = [
            {
              id: Model.VariantID.make("high"),
              settings: {
                thinkingConfig: { includeThoughts: true, thinkingLevel: "high", customOption: "keep" },
                include: ["file_search_call.results"],
              },
            },
          ]
        })
        editor.update(anthropicID, (provider) => {
          provider.package = "@opencode/ai/providers/anthropic"
        })
        editor.models.update(anthropicID, anthropicModel, (model) => {
          model.variants = [
            {
              id: Model.VariantID.make("high"),
              settings: {
                effort: "high",
                thinking: { type: "adaptive", display: "summarized", customNote: "keep" },
                reasoning: { effort: "high", customFlag: true },
              },
            },
          ]
        })
        editor.update(openaiID, (provider) => {
          provider.package = "@opencode/ai/providers/openai"
        })
        editor.models.update(openaiID, openaiModel, (model) => {
          model.variants = [
            {
              id: Model.VariantID.make("high"),
              settings: {
                reasoningEffort: "high",
                reasoningSummary: "auto",
                include: ["reasoning.encrypted_content", "file_search_call.results"],
              },
            },
          ]
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              [googleID]: { package: "@opencode/ai/providers/openai" },
              [anthropicID]: { package: "@opencode/ai/providers/google/interactions" },
              [openaiID]: { package: "@opencode/ai/providers/xai" },
            },
          }),
        }),
      ])

      expect(required(yield* models.get(googleID, googleModel)).variants).toEqual([
        {
          id: Model.VariantID.make("high"),
          settings: {
            thinkingConfig: { customOption: "keep" },
            reasoningEffort: "high",
            reasoningSummary: "auto",
            include: ["file_search_call.results", "reasoning.encrypted_content"],
          },
        },
      ])
      expect(required(yield* models.get(anthropicID, anthropicModel)).variants).toEqual([
        {
          id: Model.VariantID.make("high"),
          settings: {
            thinking: { customNote: "keep" },
            reasoning: { customFlag: true },
            thinkingLevel: "high",
            thinkingSummaries: "auto",
          },
        },
      ])
      expect(required(yield* models.get(openaiID, openaiModel)).variants).toEqual([
        {
          id: Model.VariantID.make("high"),
          settings: {
            reasoningEffort: "high",
            reasoningSummary: "auto",
            include: ["file_search_call.results", "reasoning.encrypted_content"],
          },
        },
      ])
    }),
  )

  it.effect(
    "respells custom model variants generated by an earlier config layer when a later layer changes package",
    () =>
      Effect.gen(function* () {
        const models = yield* Model.Service
        const providerID = Provider.ID.make("custom")
        const reasoner = Model.ID.make("custom-reasoner")
        const defaulted = Model.ID.make("custom-defaulted")
        const disabled = Model.ID.make("custom-disabled")
        yield* addPlugin([
          new Document({
            type: "document",
            info: decode({
              providers: {
                [providerID]: {
                  package: "@opencode/ai/providers/google/interactions",
                  models: {
                    [reasoner]: {
                      capabilities: { reasoning: { supported: true, effort: ["low", "high", "xhigh"] } },
                      variants: [{ id: "high", headers: { "x-layer": "one" } }],
                    },
                    [defaulted]: { name: "Defaulted" },
                    [disabled]: { capabilities: { reasoning: { supported: false } } },
                  },
                },
              },
            }),
          }),
          new Document({
            type: "document",
            info: decode({
              providers: {
                [providerID]: {
                  models: {
                    [reasoner]: { package: "@opencode/ai/providers/google" },
                    [defaulted]: { package: "@opencode/ai/providers/google" },
                    [disabled]: { package: "@opencode/ai/providers/google" },
                  },
                },
              },
            }),
          }),
        ])

        const gemini = (id: string) => ({
          id: Model.VariantID.make(id),
          settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: id } },
        })
        expect(required(yield* models.get(providerID, reasoner)).variants).toEqual([
          gemini("low"),
          { ...gemini("high"), headers: { "x-layer": "one" } },
          gemini("xhigh"),
        ])
        expect(required(yield* models.get(providerID, defaulted)).variants).toEqual(
          ["low", "medium", "high"].map(gemini),
        )
        expect(required(yield* models.get(providerID, disabled)).variants).toEqual([])
      }),
  )

  it.effect("keeps a moved catalog model without reasoning variants free of variants", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const providerID = Provider.ID.make("bedrock")
      const modelID = Model.ID.make("anthropic.claude-plain")
      yield* providers.transform((editor) => {
        editor.models.update(providerID, modelID, (model) => {
          model.package = "@opencode/ai/providers/amazon-bedrock"
        })
      })
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              bedrock: { models: { [modelID]: { package: "@opencode/ai/providers/amazon-bedrock/mantle" } } },
            },
          }),
        }),
      ])

      expect(required(yield* models.get(providerID, modelID)).variants).toEqual([])
    }),
  )

  it.effect("builds configured reasoning variants after provider and model package normalization", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      const providerID = Provider.ID.make("custom")
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "aisdk:@ai-sdk/openai",
                models: {
                  effort: {
                    capabilities: { reasoning: { supported: true, effort: ["default", "low", "high"] } },
                    variants: [{ id: "high", headers: { "x-tier": "high" } }],
                  },
                  gpt: {
                    package: "aisdk:@ai-sdk/openai",
                    capabilities: { reasoning: { supported: true, effort: ["low", "high"] } },
                    variants: [{ id: "high", headers: { "x-tier": "high" } }],
                  },
                  "claude-sonnet-4-5": {
                    package: "aisdk:@ai-sdk/anthropic",
                    capabilities: { reasoning: { supported: true, budget: { min: 1024 } } },
                    limit: { output: 64_000 },
                  },
                  "gemini-3.1-pro": {
                    package: "aisdk:@ai-sdk/google",
                    capabilities: { reasoning: { supported: true, effort: ["low", "high"] } },
                  },
                  "magistral-medium": {
                    package: "aisdk:@ai-sdk/mistral",
                    capabilities: { reasoning: { supported: true, effort: ["low", "high"] } },
                  },
                  fixed: { capabilities: { reasoning: { supported: true } } },
                  plain: { capabilities: { reasoning: { supported: false } } },
                },
              },
            },
          }),
        }),
      ])

      const effort = required(yield* models.get(providerID, Model.ID.make("effort")))
      expect(effort.variants).toEqual([
        {
          id: Model.VariantID.make("low"),
          settings: { reasoningEffort: "low", reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
        },
        {
          id: Model.VariantID.make("high"),
          settings: { reasoningEffort: "high", reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
          headers: { "x-tier": "high" },
        },
      ])
      const gpt = required(yield* models.get(providerID, Model.ID.make("gpt")))
      expect(gpt.package).toBe("@opencode/ai/providers/openai")
      expect(gpt.variants).toEqual(effort.variants)
      const claude = required(yield* models.get(providerID, Model.ID.make("claude-sonnet-4-5")))
      expect(claude.package).toBe("@opencode/ai/providers/anthropic")
      expect(claude.variants).toEqual([
        { id: Model.VariantID.make("high"), settings: { thinking: { type: "enabled", budgetTokens: 16_000 } } },
        { id: Model.VariantID.make("max"), settings: { thinking: { type: "enabled", budgetTokens: 31_999 } } },
      ])
      const gemini = required(yield* models.get(providerID, Model.ID.make("gemini-3.1-pro")))
      expect(gemini.package).toBe("@opencode/ai/providers/google")
      expect(gemini.variants).toEqual([
        {
          id: Model.VariantID.make("low"),
          settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "low" } },
        },
        {
          id: Model.VariantID.make("high"),
          settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "high" } },
        },
      ])
      const magistral = required(yield* models.get(providerID, Model.ID.make("magistral-medium")))
      expect(magistral.package).toBe("@opencode/ai/providers/mistral")
      expect(magistral.variants).toEqual([
        { id: Model.VariantID.make("low"), settings: { reasoningEffort: "low" } },
        { id: Model.VariantID.make("high"), settings: { reasoningEffort: "high" } },
      ])
      expect(required(yield* models.get(providerID, Model.ID.make("fixed"))).variants).toEqual([])
      expect(required(yield* models.get(providerID, Model.ID.make("plain"))).variants).toEqual([])
    }),
  )

  it.effect("applies configured release date, temperature support, and reasoning field", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              custom: {
                package: "aisdk:@ai-sdk/openai-compatible",
                models: {
                  reasoner: {
                    releaseDate: "2026-02-03",
                    capabilities: { temperature: false, freeform: ["text", "regex"] },
                    compatibility: { reasoningField: "reasoning_content" },
                  },
                },
              },
            },
          }),
        }),
      ])

      const model = required(yield* models.get(Provider.ID.make("custom"), Model.ID.make("reasoner")))
      expect(model.time.released).toBe(Date.UTC(2026, 1, 3))
      expect(model.capabilities.temperature).toBe(false)
      expect(model.capabilities.freeform).toEqual(["text", "regex"])
      expect(model.compatibility?.reasoningField).toBe("reasoning_content")
    }),
  )

  it.effect("keeps configured model variant bodies unchanged", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      const providerID = Provider.ID.opencode
      const modelID = Model.ID.make("alpha-gpt-next")
      const entries = [
        new Document({
          type: "document",
          info: decode({
            providers: {
              opencode: {
                package: "aisdk:@ai-sdk/openai",
                settings: { baseURL: "https://opencode.test/v1" },
                models: {
                  "alpha-gpt-next": {
                    variants: [
                      {
                        id: "high",
                        body: {
                          reasoningEffort: "high",
                          reasoningSummary: "auto",
                          include: ["reasoning.encrypted_content"],
                        },
                      },
                    ],
                  },
                },
              },
            },
          }),
        }),
      ]

      yield* addPlugin(entries)

      const model = required(yield* models.get(providerID, modelID))
      expect(model.variants).toMatchObject([
        {
          id: "high",
          body: {
            reasoningEffort: "high",
            reasoningSummary: "auto",
            include: ["reasoning.encrypted_content"],
          },
        },
      ])
    }),
  )

  it.effect("keeps layered model variant bodies unchanged", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      const providerID = Provider.ID.opencode
      const modelID = Model.ID.make("alpha-gpt-next")
      const entries = [
        new Document({
          type: "document",
          info: decode({
            providers: {
              opencode: {
                package: "aisdk:@ai-sdk/openai",
                settings: { baseURL: "https://opencode.test/v1" },
              },
            },
          }),
        }),
        new Document({
          type: "document",
          info: decode({
            providers: {
              opencode: {
                models: {
                  "alpha-gpt-next": {
                    variants: [{ id: "high", body: { reasoningEffort: "high" } }],
                  },
                },
              },
            },
          }),
        }),
      ]

      yield* addPlugin(entries)

      const model = required(yield* models.get(providerID, modelID))
      expect(model.variants?.[0]).toMatchObject({
        id: "high",
        body: { reasoningEffort: "high" },
      })
    }),
  )

  it.effect("keeps external model transform edits on a configured canonical alias", () =>
    withEnv({ CUSTOM_API_KEY: "secret" }, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        const models = yield* Model.Service
        const providerID = Provider.ID.make("custom")
        const modelID = Model.ID.make("chat")
        yield* providers.transform((editor) => {
          editor.update(Provider.ID.anthropic, (provider) => {
            provider.package = "aisdk:@ai-sdk/anthropic"
          })
          editor.models.update(Provider.ID.anthropic, modelID, (model) => {
            model.headers = { base: "yes" }
          })
        })
        yield* models.transform((editor) => {
          editor.update(providerID, modelID, (model) => {
            model.headers = { ...model.headers, probe: "yes" }
          })
        })
        yield* addPlugin([
          new Document({
            type: "document",
            info: decode({
              providers: {
                custom: {
                  canonical: "anthropic",
                  env: ["CUSTOM_API_KEY"],
                  models: { chat: { limit: { context: 32000 } } },
                },
              },
            }),
          }),
        ])

        const model = required(yield* models.get(providerID, modelID))
        expect(model.headers).toEqual({ base: "yes", probe: "yes" })
        expect(model.limit.context).toBe(32000)
      }),
    ),
  )

  it.effect("loads configured providers and applies later model overrides", () =>
    withEnv({ CUSTOM_API_KEY: "secret" }, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        const models = yield* Model.Service
        const integrations = yield* Integration.Service
        const providerID = Provider.ID.make("custom")
        const modelID = Model.ID.make("chat")
        const entries = [
          new Document({
            type: "document",
            info: decode({
              model: "custom/first",
              providers: {
                custom: {
                  name: "Configured",
                  canonical: "anthropic",
                  env: ["CUSTOM_API_KEY"],
                  package: "native",
                  headers: { first: "first", shared: "first" },
                  models: {
                    chat: {
                      name: "First",
                      compatibility: {
                        reasoningField: "vendor_reasoning",
                        maxTokensField: "max_completion_tokens",
                        requireFinishReason: false,
                        supportsEffortUpdates: false,
                        supportsThinkingBlockBinding: false,
                      },
                      capabilities: { tools: true, input: ["text"], output: ["text"] },
                      disabled: true,
                      limit: { context: 100, output: 50 },
                      cost: { input: 1, output: 2 },
                      settings: { retained: true },
                      headers: { first: "first", shared: "first" },
                      variants: [
                        {
                          id: "fast",
                          headers: { first: "first", shared: "first" },
                        },
                      ],
                    },
                  },
                },
              },
            }),
          }),
          new Document({
            type: "document",
            info: decode({
              model: "custom/default",
              providers: {
                custom: {
                  package: "aisdk:custom-sdk",
                  canonical: "anthropic",
                  settings: { baseURL: "https://example.test" },
                  headers: { last: "last", shared: "last" },
                  models: {
                    default: {
                      name: "Default",
                    },
                    chat: {
                      modelID: "api-chat",
                      name: "Last",
                      limit: { output: 75 },
                      headers: { last: "last", shared: "last" },
                      variants: [
                        {
                          id: "fast",
                          headers: { last: "last", shared: "last" },
                        },
                        {
                          id: "slow",
                          headers: { slow: "slow" },
                        },
                      ],
                    },
                  },
                },
              },
            }),
          }),
          new Document({
            type: "document",
            info: decode({
              providers: {
                custom: { name: "Renamed" },
              },
            }),
          }),
        ]

        yield* providers.transform((editor) => {
          editor.update(Provider.ID.anthropic, (provider) => {
            provider.package = "aisdk:@ai-sdk/anthropic"
          })
          editor.models.update(Provider.ID.anthropic, modelID, (model) => {
            model.variants = [{ id: Model.VariantID.make("fast"), settings: { effort: "high" } }]
          })
        })
        let transformed: Model.Info["limit"] | undefined
        yield* models.transform((editor) => {
          const model = editor.get(providerID, modelID)
          if (!model) return
          transformed = { ...model.limit }
          model.limit = { context: 10, output: 1 }
        })
        yield* addPlugin(entries)
        expect(transformed).toEqual({ context: 100, output: 75 })

        const provider = required(yield* providers.get(providerID))
        const model = required(yield* models.get(providerID, modelID))
        expect((yield* models.default())?.id).toBe(Model.ID.make("default"))
        expect(provider.name).toBe("Renamed")
        expect(provider.canonical).toBe(Provider.ID.anthropic)
        expect(model.canonical).toBe(Provider.ID.anthropic)
        expect(model.providerID).toBe(providerID)
        expect((yield* integrations.get(Integration.ID.make("custom")))?.methods).toContainEqual({
          type: "env",
          names: ["CUSTOM_API_KEY"],
        })
        expect((yield* integrations.get(Integration.ID.make("custom")))?.name).toBe("Renamed")
        expect(provider.activation).toBe("enabled")
        expect(provider.package).toBe("aisdk:custom-sdk")
        expect(model.package).toBe("aisdk:custom-sdk")
        expect(provider.settings).toEqual({ baseURL: "https://example.test" })
        expect(provider.headers).toEqual({ first: "first", shared: "last", last: "last" })
        expect(model.id).toBe(modelID)
        expect(model.modelID).toBe(Model.ID.make("api-chat"))
        expect(model.name).toBe("Last")
        expect(model.compatibility).toEqual({
          reasoningField: "vendor_reasoning",
          maxTokensField: "max_completion_tokens",
          requireFinishReason: false,
          supportsEffortUpdates: false,
          supportsThinkingBlockBinding: false,
        })
        expect(model.capabilities).toEqual({ tools: true, input: ["text"], output: ["text"] })
        expect(model.enabled).toBe(false)
        expect(model.limit).toEqual({ context: 100, output: 75 })
        expect(model.cost).toEqual([
          {
            input: Money.USDPerMillionTokens.make(1),
            output: Money.USDPerMillionTokens.make(2),
            cache: {
              read: Money.USDPerMillionTokens.zero,
              write: Money.USDPerMillionTokens.zero,
            },
            tier: undefined,
          },
        ])
        expect(model.settings).toEqual({ baseURL: "https://example.test", retained: true })
        expect(model.headers).toEqual({ first: "first", shared: "last", last: "last" })
        expect(model.variants?.map((variant) => variant.id)).toEqual([
          Model.VariantID.make("fast"),
          Model.VariantID.make("slow"),
        ])
        expect(model.variants?.[0]?.headers).toEqual({ first: "first", shared: "last", last: "last" })
        expect(model.variants?.[0]?.settings).toEqual({ effort: "high" })
        expect(model.variants?.[1]?.headers).toEqual({ slow: "slow" })
      }),
    ),
  )

  it.effect("applies realtime protocol, transports, and auth from provider config", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      yield* addPlugin([
        new Document({
          type: "document",
          info: decode({
            providers: {
              litellm: {
                name: "LiteLLM",
                settings: { baseURL: "https://litellm.example.com/v1", apiKey: "sk-test" },
                models: {
                  "vertex-gemini-live": {
                    name: "Gemini Live (Vertex via LiteLLM)",
                    type: "realtime",
                    modelID: "vertex_ai/gemini-live-2.5-flash",
                    realtime: {
                      protocol: "openai-realtime",
                      transports: ["websocket"],
                      auth: "direct",
                    },
                  },
                },
              },
              "local-voice": {
                name: "Local Voice",
                settings: { baseURL: "http://127.0.0.1:8000/v1" },
                models: {
                  voxtral: {
                    type: "realtime",
                    realtime: {
                      protocol: "openai-realtime",
                      transports: ["websocket"],
                      auth: "none",
                    },
                  },
                },
              },
            },
          }),
        }),
      ])
      const realtime = yield* models.available(["realtime"])
      const gateway = required(
        realtime.find((item) => item.providerID === "litellm" && item.id === "vertex-gemini-live"),
      )
      const local = required(realtime.find((item) => item.providerID === "local-voice" && item.id === "voxtral"))
      expect(gateway.modelID).toBe(Model.ID.make("vertex_ai/gemini-live-2.5-flash"))
      expect(gateway.settings).toEqual({ baseURL: "https://litellm.example.com/v1", apiKey: "sk-test" })
      expect(gateway.realtime).toEqual({
        protocol: "openai-realtime",
        transports: ["websocket"],
        auth: "direct",
      })
      expect(local.settings).toEqual({ baseURL: "http://127.0.0.1:8000/v1" })
      expect(local.realtime).toEqual({
        protocol: "openai-realtime",
        transports: ["websocket"],
        auth: "none",
      })
    }),
  )
})
