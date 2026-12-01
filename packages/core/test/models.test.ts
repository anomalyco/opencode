import { describe, expect, test } from "bun:test"
import { Money } from "@opencode/schema/money"
import { Effect, Exit, Fiber, Layer, Ref, Scope, Stream, Tracer } from "effect"
import { TestClock } from "effect/testing"
import { HttpClient, HttpClientResponse } from "effect/http"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/util/effect/app-node-platform"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { Flag } from "@opencode/core/flag"
import { KV } from "@opencode/core/kv"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { bodyDigest, ModelsDev } from "@opencode/core/models-dev"
import { committedSnapshot, compileModelsSnapshot } from "../script/models-snapshot"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionUsage } from "@opencode/core/session/usage"
import { location } from "./fixture/location"
import { it } from "./lib/effect"

const cacheKey = "models-dev:v4:catalog"
const metaKey = `${cacheKey}:meta`

test("normalizes permissive interleaved values to compatibility", () => {
  expect(Model.compatibility("reasoning_text")).toEqual({ reasoningField: "reasoning_text" })
  expect(Model.compatibility({ field: "vendor_reasoning" })).toEqual({ reasoningField: "vendor_reasoning" })
  expect(Model.compatibility(true)).toBeUndefined()
  expect(Model.compatibility(false)).toBeUndefined()
})

// A chat model in the models.dev v2 shape, served over one OpenAI-compatible API.
const sourceModel = (id: string, input: Record<string, unknown> = {}) => ({
  id,
  type: "chat",
  name: id,
  description: "A model",
  release_date: "2026-01-01",
  modalities: { input: ["text"], output: ["text"] },
  capabilities: { tools: { supported: true }, reasoning: { supported: false }, temperature: true },
  limit: { context: 128000, output: 8192 },
  api: {
    "chat-completions": {
      base_url: "https://api.example.test/v1",
      sdk: { aisdk: "@ai-sdk/openai-compatible", opencodeai: "@opencode/ai/providers/openai-compatible" },
    },
  },
  ...input,
})

const fixture = {
  acme: {
    id: "acme",
    name: "Acme",
    env: ["ACME_API_KEY"],
    models: {
      "acme-1": sourceModel("acme-1", {
        name: "Acme One",
        api: {
          "chat-completions": {
            base_url: "https://api.acme.test/v1",
            sdk: { aisdk: "@ai-sdk/openai-compatible", opencodeai: "@opencode/ai/providers/openai-compatible" },
            compatibility: { reasoning_field: "vendor_reasoning" },
          },
        },
      }),
    },
  },
}

const zeroCost = [
  {
    input: Money.USDPerMillionTokens.zero,
    output: Money.USDPerMillionTokens.zero,
    cache: { read: Money.USDPerMillionTokens.zero, write: Money.USDPerMillionTokens.zero },
  },
]

const fixtureSnapshot = [
  {
    info: {
      id: Provider.ID.make("acme"),
      name: "Acme",
      activation: "auto",
      package: "@opencode/ai/providers/openai-compatible",
      settings: { baseURL: "https://api.acme.test/v1" },
    },
    models: [
      {
        id: Model.ID.make("acme-1"),
        modelID: Model.ID.make("acme-1"),
        providerID: Provider.ID.make("acme"),
        type: "chat",
        name: "Acme One",
        compatibility: { reasoningField: "vendor_reasoning" },
        family: undefined,
        package: undefined,
        settings: { provider: "acme" },
        capabilities: { tools: true, input: ["text"], output: ["text"], temperature: true },
        variants: [],
        time: { released: Date.parse("2026-01-01") },
        cost: zeroCost,
        status: "active",
        enabled: true,
        limit: { context: 128000, input: undefined, output: 8192 },
        headers: undefined,
        body: undefined,
      },
    ],
    environment: ["ACME_API_KEY"],
  },
] satisfies readonly ModelsDev.Snapshot[]

const fixture2 = {
  beta: {
    id: "beta",
    name: "Beta",
    env: ["BETA_API_KEY"],
    models: {
      "beta-1": sourceModel("beta-1", {
        name: "Beta One",
        release_date: "2026-02-01",
        capabilities: { tools: { supported: false }, reasoning: { supported: false }, temperature: false },
        limit: { context: 64000, output: 4096 },
      }),
    },
  },
}

const fixture2Snapshot = [
  {
    info: {
      id: Provider.ID.make("beta"),
      name: "Beta",
      activation: "auto",
      package: "@opencode/ai/providers/openai-compatible",
      settings: { baseURL: "https://api.example.test/v1" },
    },
    models: [
      {
        id: Model.ID.make("beta-1"),
        modelID: Model.ID.make("beta-1"),
        providerID: Provider.ID.make("beta"),
        type: "chat",
        name: "Beta One",
        compatibility: undefined,
        family: undefined,
        package: undefined,
        settings: { provider: "beta" },
        capabilities: { tools: false, input: ["text"], output: ["text"], temperature: false },
        variants: [],
        time: { released: Date.parse("2026-02-01") },
        cost: zeroCost,
        status: "active",
        enabled: true,
        limit: { context: 64000, input: undefined, output: 4096 },
        headers: undefined,
        body: undefined,
      },
    ],
    environment: ["BETA_API_KEY"],
  },
] satisfies readonly ModelsDev.Snapshot[]

interface MockState {
  body: string
  status: number
  etag?: string
  calls: Array<{ url: string; userAgent: string | null; ifNoneMatch?: string }>
}

const makeMockClient = (state: Ref.Ref<MockState>) =>
  HttpClient.make((request) =>
    Effect.gen(function* () {
      yield* Ref.update(state, (s) => ({
        ...s,
        calls: [
          ...s.calls,
          {
            url: request.url,
            userAgent: request.headers["user-agent"] ?? null,
            ifNoneMatch: request.headers["if-none-match"],
          },
        ],
      }))
      const s = yield* Ref.get(state)
      return HttpClientResponse.fromWeb(
        request,
        new Response(s.status === 304 ? null : s.body, {
          status: s.status,
          headers: s.etag ? { etag: s.etag } : {},
        }),
      )
    }),
  )

interface MockCache {
  readonly values: Map<string, KV.Value>
  readonly reads: string[]
}

const makeMockKV = (cache: MockCache, failWrite = false) =>
  Layer.mock(KV.Service, {
    get: (key) =>
      Effect.sync(() => {
        cache.reads.push(key)
        return cache.values.get(key)
      }),
    set: failWrite
      ? () => Effect.die(new Error('Failed query: insert into "kv"'))
      : (key, value) => Effect.sync(() => cache.values.set(key, value)).pipe(Effect.asVoid),
    remove: (key) => Effect.sync(() => cache.values.delete(key)).pipe(Effect.asVoid),
    scan: (options) =>
      Effect.sync(() => {
        const entries = [...cache.values.entries()]
          .filter(([key]) => key.startsWith(options.prefix) && (!options.after || key > options.after))
          .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
          .slice(0, options.limit ?? 100)
          .map(([key, value]) => ({ key, value }))
        return { entries }
      }),
  })

const buildLayer = (
  state: Ref.Ref<MockState>,
  cache: MockCache,
  options: ModelsDev.Options = { fetch: false },
  failWrite = false,
) =>
  // Layer.fresh is required because the ModelsDev implementation is a module-level Layer constant,
  // and Effect.provide uses a process-global MemoMap by default — without fresh,
  // every test would reuse the cachedInvalidateWithTTL state from the first run.
  Layer.fresh(
    AppNodeBuilder.build(LayerNode.group([ModelsDev.node, Bus.node]), [
      ModelsDev.node.replace(ModelsDev.configured(options)),
      LayerNodePlatform.httpClient.replace(Layer.succeed(HttpClient.HttpClient, makeMockClient(state))),
      KV.node.replace(makeMockKV(cache, failWrite)),
    ]),
  )

const makeCache = (): MockCache => ({ values: new Map(), reads: [] })

const writeCacheText = (cache: MockCache, text: string, updatedAt = Date.now()) =>
  cache.values.set(cacheKey, { updatedAt, digest: bodyDigest(text), body: text })

const writeCache = (cache: MockCache, data: object, updatedAt?: number) =>
  writeCacheText(cache, JSON.stringify(data), updatedAt)

const provided = <A, E>(
  state: Ref.Ref<MockState>,
  cache: MockCache,
  eff: Effect.Effect<A, E, ModelsDev.Service | Bus.Service | Scope.Scope>,
) => eff.pipe(Effect.provide(buildLayer(state, cache)))

const initialState: MockState = {
  body: JSON.stringify(fixture),
  status: 200,
  calls: [],
}

describe("ModelsDev Service", () => {
  it.live("get() returns normalized snapshots from KV when a cache entry exists", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, fixture)
      const state = yield* Ref.make(initialState)
      const result = yield* provided(
        state,
        cache,
        ModelsDev.Service.use((s) => s.get()),
      )
      expect(result).toEqual(fixtureSnapshot)
      const final = yield* Ref.get(state)
      expect(final.calls).toEqual([])
    }),
  )

  it.live("takes each model's package from its first API and skips URLs packages build themselves", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const azureAPI = (protocol: string, opencodeai: string) => ({
        [protocol]: {
          base_url: "https://${AZURE_RESOURCE_NAME}.openai.azure.com/openai/v1",
          sdk: { aisdk: "@ai-sdk/azure", opencodeai },
        },
      })
      writeCache(cache, {
        acme: {
          ...fixture.acme,
          models: {
            ...fixture.acme.models,
            "acme-responses": sourceModel("acme-responses", {
              api: {
                responses: {
                  base_url: "https://api.acme.test/v1",
                  sdk: { aisdk: "@ai-sdk/openai", opencodeai: "@opencode/ai/providers/openai/responses" },
                  capabilities: {
                    tools: { freeform: ["text", "future-grammar", "lark"] },
                    effort_updates: true,
                    system_updates: true,
                  },
                },
                "chat-completions": {
                  base_url: "https://other.acme.test/v1",
                  sdk: { aisdk: "@ai-sdk/openai" },
                  capabilities: { tools: { freeform: ["regex"] } },
                },
              },
            }),
            "acme-fallback": sourceModel("acme-fallback", {
              api: {
                messages: {
                  base_url: "https://claude.acme.test/v1",
                  sdk: { aisdk: "@ai-sdk/anthropic" },
                  capabilities: { tools: { freeform: ["future-grammar"] }, effort_updates: false },
                },
              },
            }),
          },
        },
        azure: {
          id: "azure",
          name: "Azure",
          env: ["AZURE_RESOURCE_NAME", "AZURE_API_KEY"],
          models: {
            "gpt-5": sourceModel("gpt-5", { api: azureAPI("responses", "@opencode/ai/providers/azure/responses") }),
            "custom-chat": sourceModel("custom-chat", {
              api: azureAPI("chat-completions", "@opencode/ai/providers/azure/chat"),
            }),
            claude: sourceModel("claude", {
              api: {
                messages: {
                  base_url: "https://${AZURE_RESOURCE_NAME}.services.ai.azure.com/anthropic/v1",
                  sdk: { aisdk: "@ai-sdk/anthropic", opencodeai: "@opencode/ai/providers/anthropic-compatible" },
                },
              },
            }),
          },
        },
      })
      const state = yield* Ref.make(initialState)
      const [acme, azure] = yield* provided(
        state,
        cache,
        ModelsDev.Service.use((service) => service.get()),
      )
      const acmeModel = (id: string) => acme?.models.find((model) => model.id === id)
      expect(acmeModel("acme-responses")?.package).toBe("@opencode/ai/providers/openai/responses")
      expect(acmeModel("acme-responses")?.settings).toBeUndefined()
      expect(acmeModel("acme-responses")?.capabilities.freeform).toEqual(["text", "lark"])
      expect(acmeModel("acme-1")?.capabilities.freeform).toBeUndefined()
      // Without an opencode package, the AI SDK package maps to the native one as before.
      expect(acmeModel("acme-fallback")?.package).toBe("@opencode/ai/providers/anthropic")
      expect(acmeModel("acme-fallback")?.capabilities.freeform).toEqual([])
      // Only a yes on the model's API is passed on; false leaves the protocol's own detection.
      expect(acmeModel("acme-responses")?.compatibility).toMatchObject({
        supportsEffortUpdates: true,
        supportsSystemUpdates: true,
      })
      expect(acmeModel("acme-fallback")?.compatibility?.supportsEffortUpdates).toBeUndefined()
      expect(acmeModel("acme-fallback")?.settings).toEqual({ baseURL: "https://claude.acme.test/v1" })

      const azureModel = (id: string) => azure?.models.find((model) => model.id === id)
      expect(azure?.info.package).toBe("@opencode/ai/providers/azure/responses")
      expect(azure?.info.settings).toBeUndefined()
      expect(azureModel("gpt-5")?.package).toBeUndefined()
      expect(azureModel("gpt-5")?.settings).toBeUndefined()
      expect(azureModel("custom-chat")?.package).toBe("@opencode/ai/providers/azure/chat")
      expect(azureModel("custom-chat")?.settings).toBeUndefined()
      expect(azureModel("claude")?.settings).toEqual({
        baseURL: "https://${AZURE_RESOURCE_NAME}.services.ai.azure.com/anthropic/v1",
        provider: "azure",
      })
    }),
  )

  it.live("keeps non-chat models with their type, maps MIME modalities, and skips malformed models", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, {
        acme: {
          ...fixture.acme,
          models: {
            ...fixture.acme.models,
            "acme-image": sourceModel("acme-image", {
              type: "image",
              modalities: { input: ["text", "image/png", "application/pdf"], output: ["image/png", "image/webp"] },
              api: {
                "chat-completions": {
                  base_url: "https://api.example.test/v1",
                  sdk: { aisdk: "@acme/ai-sdk-provider" },
                },
                images: {
                  base_url: "https://api.example.test/v1",
                  sdk: {
                    aisdk: "@acme/ai-sdk-provider",
                    opencodeai: "@opencode/ai/providers/openai-compatible/images",
                  },
                },
              },
              experimental: { modes: { fast: {} } },
              future_field: { anything: true },
            }),
            "acme-broken": { id: "acme-broken", type: "chat" },
            "acme-sdk-image": sourceModel("acme-sdk-image", {
              type: "image",
              api: { images: { base_url: "https://api.example.test/v1", sdk: { aisdk: "@acme/ai-sdk-provider" } } },
            }),
          },
        },
      })
      const state = yield* Ref.make(initialState)
      const [acme] = yield* provided(
        state,
        cache,
        ModelsDev.Service.use((service) => service.get()),
      )
      expect(acme?.models.map((model) => [model.id, model.type])).toEqual([
        ["acme-1", "chat"],
        ["acme-image", "image"],
        ["acme-image-fast", "image"],
      ])
      expect(acme?.models[1]?.capabilities).toMatchObject({ input: ["text", "image", "pdf"], output: ["image"] })
      expect(acme?.models[1]?.package).toBe("@opencode/ai/providers/openai-compatible/images")
      // Without an opencode package a non-chat model is left out ("acme-sdk-image" above).
    }),
  )

  it.live("maps per-token text prices, context tiers, and mode multipliers onto cost", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, {
        acme: {
          ...fixture.acme,
          models: {
            "acme-1": sourceModel("acme-1", {
              cost: {
                text: {
                  input: {
                    price: 2,
                    cache: { read: 0.2, write: { "5m": 2.5, "1h": 4 } },
                    overrides: [
                      { when: { context: { gt: 200000 } }, price: 4, cache: { read: 0.4 } },
                      { when: { service_tier: { equals: "flex" } }, price: 1 },
                    ],
                  },
                  output: { price: 10, overrides: [{ when: { context: { gt: 200000 } }, price: 15 }] },
                },
                image: { output: { unit: "image", price: 0.04 } },
                multipliers: [{ when: { service_tier: { equals: "priority" } }, factor: { text: 2 } }],
              },
              experimental: { modes: { fast: { service_tier: "priority", body: { service_tier: "priority" } } } },
            }),
          },
        },
      })
      const state = yield* Ref.make(initialState)
      const [acme] = yield* provided(
        state,
        cache,
        ModelsDev.Service.use((service) => service.get()),
      )
      const price = Money.USDPerMillionTokens.make
      const tier = {
        tier: { type: "context" as const, size: 200000 },
        input: price(4),
        output: price(15),
        cache: { read: price(0.4), write: price(2.5) },
      }
      expect(acme?.models[0]?.cost).toEqual([
        { input: price(2), output: price(10), cache: { read: price(0.2), write: price(2.5) } },
        tier,
      ])
      expect(acme?.models[1]?.cost).toEqual([
        { input: price(4), output: price(20), cache: { read: price(0.4), write: price(5) } },
        tier,
      ])
      expect(acme?.models[1]?.body).toEqual({ service_tier: "priority" })
    }),
  )

  it.effect("attaches the OpenAI subscription lists to openai instead of adding them as providers", () =>
    Effect.gen(function* () {
      const list = (id: string, models: Record<string, unknown>) => ({
        id,
        name: id,
        env: ["CHATGPT_ACCESS_TOKEN"],
        models,
      })
      const snapshots = yield* ModelsDev.decodeSnapshot(
        JSON.stringify({
          openai: { id: "openai", name: "OpenAI", env: ["OPENAI_API_KEY"], models: { "gpt-6": sourceModel("gpt-6") } },
          "openai-codex": list("openai-codex", {
            "gpt-6": sourceModel("gpt-6", { experimental: { modes: { fast: {} } } }),
          }),
          "openai-chatgpt": list("openai-chatgpt", { "gpt-5.5": sourceModel("gpt-5.5") }),
        }),
      )
      expect(snapshots.map((item) => item.info.id)).toEqual([Provider.ID.openai])
      expect(snapshots[0]?.subscriptions).toEqual({
        "openai-codex": ["gpt-6", "gpt-6-fast"],
        "openai-chatgpt": ["gpt-5.5"],
      })
    }),
  )

  it.effect("skips APIs whose opencode entrypoint this build doesn't have", () =>
    Effect.gen(function* () {
      const unknown = (path: string) => ({
        base_url: "https://new.acme.test/v1",
        sdk: { opencodeai: `@opencode/ai/providers/acme/${path}` },
      })
      const image = (id: string, api: Record<string, unknown>) =>
        sourceModel(id, { type: "image", modalities: { input: ["text"], output: ["image/png"] }, api })
      const [acme] = yield* ModelsDev.decodeSnapshot(
        JSON.stringify({
          acme: {
            ...fixture.acme,
            models: {
              next: sourceModel("next", {
                api: { "new-api": unknown("new-api"), ...sourceModel("next").api },
              }),
              "sdk-fallback": sourceModel("sdk-fallback", {
                api: {
                  "new-api": {
                    base_url: "https://claude.acme.test/v1",
                    sdk: { aisdk: "@ai-sdk/anthropic", opencodeai: "@opencode/ai/providers/acme/new-api" },
                  },
                },
              }),
              "unknown-only": sourceModel("unknown-only", { api: { "new-api": unknown("new-api") } }),
              "image-unknown": image("image-unknown", { images: unknown("images") }),
              "image-known": image("image-known", {
                images: unknown("images"),
                "openai-images": {
                  base_url: "https://api.acme.test/v1",
                  sdk: { opencodeai: "@opencode/ai/providers/openai-compatible/images" },
                },
              }),
            },
          },
        }),
      )
      const model = (id: string) => acme?.models.find((item) => item.id === id)
      expect(acme?.models.map((item) => item.id)).toEqual(
        ["next", "sdk-fallback", "image-known"].map((id) => Model.ID.make(id)),
      )
      expect(acme?.info).toMatchObject({
        package: "@opencode/ai/providers/openai-compatible",
        settings: { baseURL: "https://api.example.test/v1" },
      })
      expect(model("next")).toMatchObject({ package: undefined, settings: { provider: "acme" } })
      expect(model("sdk-fallback")).toMatchObject({
        package: "@opencode/ai/providers/anthropic",
        settings: { baseURL: "https://claude.acme.test/v1" },
      })
      expect(model("image-known")).toMatchObject({
        package: "@opencode/ai/providers/openai-compatible/images",
        settings: { baseURL: "https://api.acme.test/v1" },
      })
    }),
  )

  it.effect("prices a speed from its tier's own prices when the tier has no multiplier", () =>
    Effect.gen(function* () {
      const flex = { service_tier: { equals: "flex" } }
      const [acme] = yield* ModelsDev.decodeSnapshot(
        JSON.stringify({
          acme: {
            ...fixture.acme,
            models: {
              "acme-1": sourceModel("acme-1", {
                capabilities: { tools: { supported: true }, reasoning: { supported: false }, service_tier: ["flex"] },
                cost: {
                  text: {
                    input: {
                      price: 2.5,
                      cache: { read: 0.25 },
                      overrides: [
                        { when: { context: { gt: 272000 } }, price: 5, cache: { read: 0.5 } },
                        { when: flex, price: 1.25, cache: { read: 0.13 } },
                        { when: { ...flex, context: { gt: 272000 } }, price: 2.5, cache: { read: 0.25 } },
                      ],
                    },
                    output: {
                      price: 15,
                      overrides: [
                        { when: { context: { gt: 272000 } }, price: 22.5 },
                        { when: flex, price: 7.5 },
                        { when: { ...flex, context: { gt: 272000 } }, price: 11.25 },
                      ],
                    },
                  },
                },
              }),
            },
          },
        }),
        true,
      )
      const price = Money.USDPerMillionTokens.make
      const cost = acme?.models.find((item) => item.id === "acme-1-flex")?.cost ?? []
      // Above 272k tokens the tier's long-context prices apply, not the standard tier's.
      expect(
        SessionUsage.calculateCost(cost, { input: 300_000, output: 1_000, reasoning: 0, cache: { read: 0, write: 0 } }),
      ).toBe(Money.USD.make(0.76125))
      expect(cost).toEqual([
        { input: price(1.25), output: price(7.5), cache: { read: price(0.13), write: price(0) } },
        {
          tier: { type: "context" as const, size: 272000 },
          input: price(2.5),
          output: price(11.25),
          cache: { read: price(0.25), write: price(0) },
        },
      ])
    }),
  )

  it.effect("does not price a speed from its tier's prices when the text prices are not per token", () =>
    Effect.gen(function* () {
      const [acme] = yield* ModelsDev.decodeSnapshot(
        JSON.stringify({
          acme: {
            ...fixture.acme,
            models: {
              "acme-1": sourceModel("acme-1", {
                capabilities: { tools: { supported: true }, reasoning: { supported: false }, service_tier: ["flex"] },
                cost: {
                  text: {
                    input: {
                      unit: "character",
                      price: 2,
                      overrides: [{ when: { service_tier: { equals: "flex" } }, price: 5 }],
                    },
                    output: { unit: "character", price: 10 },
                  },
                },
              }),
            },
          },
        }),
        true,
      )
      const model = (id: string) => acme?.models.find((item) => item.id === id)
      expect(model("acme-1")?.cost).toEqual(zeroCost)
      expect(model("acme-1-flex")?.cost).toEqual(zeroCost)
    }),
  )

  it.effect("lists each service tier as a model of its own, marked as a speed of the model", () =>
    Effect.gen(function* () {
      const api = (protocol: string, opencodeai: string) => ({
        [protocol]: { base_url: "https://api.acme.test/v1", sdk: { opencodeai } },
      })
      const tiers = (input: Record<string, unknown>) => ({
        capabilities: { tools: { supported: true }, reasoning: { supported: false }, ...input },
      })
      const catalog = JSON.stringify({
        acme: {
          ...fixture.acme,
          models: {
            "acme-1": sourceModel("acme-1", {
              name: "Acme One",
              ...tiers({ service_tier: ["ultrafast", "priority", "flex"] }),
              cost: {
                text: { input: { price: 2 }, output: { price: 10 } },
                multipliers: [
                  { when: { service_tier: { equals: "priority" } }, factor: 2 },
                  // Only the multiplier whose dates hold today applies.
                  { when: { service_tier: { equals: "ultrafast" }, date: { lt: "2020-01-01" } }, factor: 3 },
                  { when: { service_tier: { equals: "ultrafast" }, date: { gte: "2020-01-01" } }, factor: 6 },
                ],
              },
              experimental: {
                modes: {
                  // Kept in the catalog for versions that don't read the tiers; the tier takes its place.
                  fast: { service_tier: "priority", body: { service_tier: "priority" }, headers: { "x-old": "1" } },
                  pro: { body: { reasoning: { mode: "pro" } } },
                },
              },
            }),
            // A real model already has the ID the tier would take.
            "acme-2": sourceModel("acme-2", tiers({ service_tier: ["flex"] })),
            "acme-2-flex": sourceModel("acme-2-flex"),
            claude: sourceModel("claude", {
              ...tiers({ service_tier: ["fast"] }),
              api: api("messages", "@opencode/ai/providers/anthropic"),
            }),
            nova: sourceModel("nova", {
              ...tiers({ service_tier: ["priority", "ultrafast"] }),
              api: api("converse", "@opencode/ai/providers/amazon-bedrock"),
            }),
            // No tier list: its mode still says how to ask for the speed.
            kimi: sourceModel("kimi", {
              experimental: { modes: { priority: { body: { service_tier: "priority" } } } },
            }),
          },
        },
      })
      const [acme] = yield* ModelsDev.decodeSnapshot(catalog, true)
      const model = (id: string) => acme?.models.find((item) => item.id === id)
      const speed = (base: string, id: string, faster = true) => ({ speed: { base: Model.ID.make(base), id, faster } })

      // Slowest first, whatever order the catalog lists them in. "priority" is the tier known as fast.
      expect(acme?.models.map((item) => [item.id, item.name, item.experimental?.speed?.id])).toEqual([
        ["acme-1", "Acme One", undefined],
        ["acme-1-flex", "Acme One Flex", "flex"],
        ["acme-1-fast", "Acme One Fast", "fast"],
        ["acme-1-ultrafast", "Acme One Ultrafast", "ultrafast"],
        ["acme-1-pro", "Acme One Pro", undefined],
        ["acme-2", "acme-2", undefined],
        ["acme-2-flex", "acme-2-flex", undefined],
        ["claude", "claude", undefined],
        ["claude-fast", "claude Fast", "fast"],
        ["nova", "nova", undefined],
        ["nova-fast", "nova Fast", "fast"],
        ["nova-ultrafast", "nova Ultrafast", "ultrafast"],
        ["kimi", "kimi", undefined],
        ["kimi-priority", "kimi Priority", "priority"],
      ])
      expect(model("acme-1-flex")).toMatchObject({
        modelID: "acme-1",
        experimental: speed("acme-1", "flex", false),
        settings: { serviceTier: "flex" },
        // A tier without a multiplier keeps the base prices.
        cost: [{ input: 2, output: 10 }],
      })
      expect(model("acme-1-fast")).toMatchObject({
        experimental: speed("acme-1", "fast"),
        settings: { serviceTier: "priority" },
        cost: [{ input: 4, output: 20 }],
      })
      expect(model("acme-1-fast")?.body).toBeUndefined()
      expect(model("acme-1-fast")?.headers).toBeUndefined()
      expect(model("acme-1-ultrafast")?.cost[0]?.input).toBe(Money.USDPerMillionTokens.make(12))
      expect(model("acme-1-pro")).toMatchObject({ body: { reasoning: { mode: "pro" } } })
      // The Messages API calls its fast tier a speed, and Converse only names Bedrock's own tiers.
      expect(model("claude-fast")?.settings).toMatchObject({ speed: "fast" })
      expect(model("nova-fast")?.settings).toMatchObject({ serviceTier: "priority" })
      expect(model("nova-ultrafast")?.body).toEqual({ additionalModelRequestFields: { service_tier: "ultrafast" } })
      expect(model("kimi-priority")).toMatchObject({
        experimental: speed("kimi", "priority"),
        body: { service_tier: "priority" },
      })

      // Without speeds only the modes are models, as before, and nothing is marked.
      const [plain] = yield* ModelsDev.decodeSnapshot(catalog)
      expect(plain?.models.map((item) => item.id)).toEqual(
        ["acme-1", "acme-1-fast", "acme-1-pro", "acme-2", "acme-2-flex", "claude", "nova", "kimi", "kimi-priority"].map(
          (id) => Model.ID.make(id),
        ),
      )
      expect(plain?.models.some((item) => item.experimental)).toBe(false)
      expect(plain?.models.find((item) => item.id === "acme-1-fast")).toMatchObject({
        body: { service_tier: "priority" },
        headers: { "x-old": "1" },
      })
    }),
  )

  it.effect("skips non-chat models whose only opencode package serves another type", () =>
    Effect.gen(function* () {
      const api = (opencodeai: string) => ({
        "chat-completions": { base_url: "https://api.acme.test/v1", sdk: { opencodeai } },
      })
      const chatPackage = "@opencode/ai/providers/openai-compatible"
      const [acme] = yield* ModelsDev.decodeSnapshot(
        JSON.stringify({
          acme: {
            ...fixture.acme,
            models: {
              chat: sourceModel("chat", { api: api(chatPackage) }),
              "image-chat-only": sourceModel("image-chat-only", { type: "image", api: api(chatPackage) }),
              image: sourceModel("image", {
                type: "image",
                api: {
                  ...api(chatPackage),
                  images: api("@opencode/ai/providers/openai-compatible/images")["chat-completions"],
                },
              }),
              "decision-chat-only": sourceModel("decision-chat-only", { type: "decision", api: api(chatPackage) }),
              "decision-image-only": sourceModel("decision-image-only", {
                type: "decision",
                api: api("@opencode/ai/providers/openrouter/images"),
              }),
              decision: sourceModel("decision", {
                type: "decision",
                api: api("@opencode/ai/providers/openrouter/decisions"),
              }),
            },
          },
        }),
      )
      expect(acme?.models.map((item) => [item.id, item.type, item.package ?? acme.info.package])).toEqual([
        [Model.ID.make("chat"), "chat", chatPackage],
        [Model.ID.make("image"), "image", "@opencode/ai/providers/openai-compatible/images"],
        [Model.ID.make("decision"), "decision", "@opencode/ai/providers/openrouter/decisions"],
      ])
    }),
  )

  it.effect("lists realtime models by type, those that answer in speech and call tools also as voice models", () =>
    Effect.gen(function* () {
      const realtime = (id: string, input: Record<string, unknown> = {}) =>
        sourceModel(id, {
          type: "realtime",
          release_date: "2026-09-10",
          modalities: { input: ["audio/pcm"], output: ["text", "audio/pcm"] },
          api: { live: { base_url: "https://api.acme.test/v1", sdk: { opencodeai: "none" } } },
          ...input,
        })
      const [acme] = yield* ModelsDev.decodeSnapshot(
        JSON.stringify({
          acme: {
            ...fixture.acme,
            models: {
              chat: sourceModel("chat"),
              voice: realtime("voice", { name: "Voice 1" }),
              translate: realtime("translate", {
                capabilities: { tools: { supported: false }, reasoning: { supported: false } },
              }),
              streaming: realtime("streaming", { modalities: { input: ["audio/pcm"], output: ["text"] } }),
              retired: realtime("retired", { status: "deprecated" }),
            },
          },
        }),
      )
      // A voice session starts through the model's API, so a realtime model has no package of its own.
      expect(acme?.models.map((item) => [item.id, item.type, item.package, item.settings?.baseURL])).toEqual([
        ["chat", "chat", undefined, undefined],
        ["voice", "realtime", undefined, "https://api.acme.test/v1"],
        ["translate", "realtime", undefined, "https://api.acme.test/v1"],
        ["streaming", "realtime", undefined, "https://api.acme.test/v1"],
        ["retired", "realtime", undefined, "https://api.acme.test/v1"],
      ])
      expect(acme?.info.package).toBe("@opencode/ai/providers/openai-compatible")
      expect(acme?.voices).toEqual([{ id: "voice", name: "Voice 1", api: "live", releaseDate: "2026-09-10" }])
    }),
  )

  it.effect("keeps embedding models at their embeddings entrypoint and transcription models at their protocol", () =>
    Effect.gen(function* () {
      const [acme] = yield* ModelsDev.decodeSnapshot(
        JSON.stringify({
          acme: {
            ...fixture.acme,
            models: {
              chat: sourceModel("chat"),
              embed: sourceModel("embed", {
                type: "embedding",
                api: {
                  embeddings: {
                    base_url: "https://api.acme.test/v1",
                    sdk: { opencodeai: "@opencode/ai/providers/openai-compatible/embeddings" },
                  },
                },
              }),
              transcribe: sourceModel("transcribe", {
                type: "transcription",
                api: {
                  transcriptions: {
                    base_url: "https://api.acme.test/v1",
                    sdk: { opencodeai: "@opencode/ai/protocols/openai-transcription" },
                  },
                },
              }),
              // No OpenCode protocol for this API, so nothing can call it.
              "transcribe-unknown": sourceModel("transcribe-unknown", {
                type: "transcription",
                api: { transcriptions: { base_url: "https://api.acme.test/v1", sdk: {} } },
              }),
            },
          },
        }),
      )
      expect(acme?.models.map((item) => [item.id, item.type, item.package])).toEqual([
        ["chat", "chat", undefined],
        ["embed", "embedding", "@opencode/ai/providers/openai-compatible/embeddings"],
        ["transcribe", "transcription", "@opencode/ai/protocols/openai-transcription"],
      ])
    }),
  )

  it.live("drops model types opencode doesn't keep", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const api = {
        images: { base_url: "https://api.acme.test/v1", sdk: { opencodeai: "@opencode/ai/providers/openai/images" } },
      }
      const model = (id: string, type: string) => ({
        id,
        type,
        name: id,
        release_date: "2026-01-01",
        modalities: { input: ["text"], output: ["image"] },
        capabilities: { tools: { supported: false }, reasoning: { supported: false } },
        api,
      })
      writeCache(cache, {
        acme: {
          id: "acme",
          name: "Acme",
          env: ["ACME_API_KEY"],
          models: { "acme-image": model("acme-image", "image"), "acme-video": model("acme-video", "video") },
        },
      })
      const state = yield* Ref.make(initialState)
      const [acme] = yield* provided(
        state,
        cache,
        ModelsDev.Service.use((service) => service.get()),
      )
      expect(acme?.models.map((item) => item.id)).toEqual([Model.ID.make("acme-image")])
    }),
  )

  it.live("skips API entries and modes it can't read and keeps the model", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, {
        acme: {
          id: "acme",
          name: "Acme",
          env: ["ACME_API_KEY"],
          models: {
            "acme-1": {
              id: "acme-1",
              type: "chat",
              name: "Acme One",
              release_date: "2026-01-01",
              modalities: { input: ["text"], output: ["text"] },
              capabilities: { tools: { supported: true }, reasoning: { supported: false } },
              api: {
                future: { url: 42 },
                "chat-completions": {
                  base_url: "https://api.acme.test/v1",
                  sdk: { opencodeai: "@opencode/ai/providers/openai-compatible" },
                },
              },
              experimental: {
                modes: { future: { cost: "free" }, fast: { body: { service_tier: "priority" } } },
              },
            },
          },
        },
      })
      const state = yield* Ref.make(initialState)
      const [acme] = yield* provided(
        state,
        cache,
        ModelsDev.Service.use((service) => service.get()),
      )
      expect(acme?.info).toMatchObject({
        package: "@opencode/ai/providers/openai-compatible",
        settings: { baseURL: "https://api.acme.test/v1" },
      })
      expect(acme?.models.map((model) => model.id)).toEqual([Model.ID.make("acme-1"), Model.ID.make("acme-1-fast")])
    }),
  )

  it.live("reads a models.dev v1 catalog by converting it to v2", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, {
        acme: {
          id: "acme",
          name: "Acme",
          env: ["ACME_API_KEY"],
          npm: "@ai-sdk/openai-compatible",
          api: "https://api.acme.test/v1",
          models: {
            "acme-1": {
              id: "acme-1",
              name: "Acme One",
              release_date: "2026-01-01",
              attachment: false,
              reasoning: true,
              reasoning_options: [
                { type: "effort", values: [null, "low", "high"] },
                { type: "budget_tokens", min: 1024 },
              ],
              temperature: true,
              tool_call: true,
              interleaved: { field: "vendor_reasoning" },
              cost: { input: 1, output: 2, tiers: [{ tier: { type: "context", size: 200000 }, input: 3, output: 4 }] },
              limit: { context: 128000, output: 8192 },
            },
          },
        },
      })
      const state = yield* Ref.make(initialState)
      const [acme] = yield* provided(
        state,
        cache,
        ModelsDev.Service.use((service) => service.get()),
      )
      expect(acme?.info).toMatchObject({
        package: "@opencode/ai/providers/openai-compatible",
        settings: { baseURL: "https://api.acme.test/v1" },
      })
      expect(acme?.models[0]).toMatchObject({
        type: "chat",
        compatibility: { reasoningField: "vendor_reasoning" },
        capabilities: { tools: true, input: ["text"], output: ["text"], temperature: true },
      })
      expect(acme?.models[0]?.variants.map((variant) => String(variant.id))).toEqual(["low", "high"])
      expect(acme?.models[0]?.cost.map((item) => [item.tier?.size, item.input, item.output])).toEqual([
        [undefined, 1, 2],
        [200000, 3, 4],
      ])
    }),
  )

  it.live("falls back to /api.json when a custom mirror has no v2 catalog", () =>
    Effect.gen(function* () {
      const v1Catalog = {
        beta: {
          id: "beta",
          name: "Beta",
          env: ["BETA_API_KEY"],
          npm: "@ai-sdk/openai-compatible",
          api: "https://api.beta.test/v1",
          models: {
            "beta-1": {
              id: "beta-1",
              name: "Beta One",
              release_date: "2026-02-01",
              tool_call: true,
              limit: { context: 64000, output: 4096 },
            },
          },
        },
      }
      const urls: string[] = []
      const client = HttpClient.make((request) =>
        Effect.sync(() => {
          urls.push(request.url)
          const v1 = request.url.endsWith("/api.json")
          return HttpClientResponse.fromWeb(
            request,
            new Response(v1 ? JSON.stringify(v1Catalog) : null, { status: v1 ? 200 : 404 }),
          )
        }),
      )
      const layer = Layer.fresh(
        AppNodeBuilder.build(ModelsDev.node, [
          ModelsDev.node.replace(ModelsDev.configured({ url: "https://mirror.example", fetch: true, snapshot: false })),
          LayerNodePlatform.httpClient.replace(Layer.succeed(HttpClient.HttpClient, client)),
          KV.node.replace(makeMockKV(makeCache())),
        ]),
      )
      const [beta] = yield* ModelsDev.Service.use((service) => service.get()).pipe(Effect.provide(layer))
      expect(urls).toEqual([
        "https://mirror.example/experimental/v2.0/api.json?type=chat,decision,image,video,realtime,embedding,transcription&include=openai-codex,openai-chatgpt",
        "https://mirror.example/api.json",
      ])
      expect(beta?.models.map((model) => model.id)).toEqual([Model.ID.make("beta-1")])
    }),
  )

  it.live("get() returns empty catalog when KV is empty, fetch disabled, and the bundled snapshot is disabled", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const state = yield* Ref.make(initialState)
      const result = yield* ModelsDev.Service.use((s) => s.get()).pipe(
        Effect.provide(buildLayer(state, cache, { fetch: false, snapshot: false })),
      )
      expect(result).toEqual([])
      const final = yield* Ref.get(state)
      expect(final.calls).toEqual([])
    }),
  )

  it.live("get() falls back to the bundled snapshot when KV is empty and fetch is disabled", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const state = yield* Ref.make(initialState)
      const result = yield* provided(
        state,
        cache,
        ModelsDev.Service.use((s) => s.get()),
      )
      expect(result.length).toBeGreaterThan(0)
      const anthropic = result.find((snapshot) => snapshot.info.id === "anthropic")
      expect(anthropic?.environment).toContain("ANTHROPIC_API_KEY")
      const final = yield* Ref.get(state)
      expect(final.calls).toEqual([])
    }),
  )

  it.live("get() recovers from a corrupted KV entry by fetching a fresh catalog", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCacheText(cache, "{")
      const state = yield* Ref.make({ ...initialState, body: JSON.stringify(fixture2) })
      const context = yield* Layer.build(buildLayer(state, cache, { fetch: true, snapshot: false }))
      const result = yield* ModelsDev.Service.use((s) => s.get()).pipe(Effect.provide(context))
      expect(result).toEqual(fixture2Snapshot)
      expect(cache.values.get(cacheKey)).toMatchObject({
        body: JSON.stringify(fixture2),
        digest: bodyDigest(JSON.stringify(fixture2)),
      })
      const final = yield* Ref.get(state)
      expect(final.calls.length).toBe(1)
    }),
  )

  it.live("get() still populates the catalog when the KV cache write fails", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const state = yield* Ref.make({ ...initialState, body: JSON.stringify(fixture2) })
      const result = yield* ModelsDev.Service.use((s) => s.get()).pipe(
        Effect.provide(buildLayer(state, cache, { fetch: true, snapshot: false }, true)),
      )
      expect(result).toEqual(fixture2Snapshot)
      expect(cache.values.has(cacheKey)).toBe(false)
      const final = yield* Ref.get(state)
      expect(final.calls.length).toBe(1)
    }),
  )

  it.live("uses the default models URL when the configured URL is empty", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const state = yield* Ref.make(initialState)
      yield* ModelsDev.Service.use((service) => service.get()).pipe(
        Effect.provide(buildLayer(state, cache, { url: "", fetch: true, snapshot: false })),
      )
      expect((yield* Ref.get(state)).calls[0]?.url).toBe(
        "https://models.opencode.ai/experimental/v2.0/api.json?type=chat,decision,image,video,realtime,embedding,transcription&include=openai-codex,openai-chatgpt",
      )
    }),
  )

  it.live("get() is single-flight under concurrent calls", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const state = yield* Ref.make(initialState)
      const results = yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        return yield* Effect.all([svc.get(), svc.get(), svc.get(), svc.get(), svc.get()], {
          concurrency: "unbounded",
        })
      }).pipe(Effect.provide(buildLayer(state, cache, { fetch: true, snapshot: false })))
      for (const result of results) expect(result).toEqual(fixtureSnapshot)
      expect((yield* Ref.get(state)).calls.length).toBe(1)
    }),
  )

  it.live("get() caches across calls (later KV writes are ignored until invalidate)", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, fixture)
      const state = yield* Ref.make(initialState)
      const first = yield* provided(
        state,
        cache,
        Effect.gen(function* () {
          const svc = yield* ModelsDev.Service
          const a = yield* svc.get()
          writeCache(cache, fixture2)
          const b = yield* svc.get()
          return { a, b }
        }),
      )
      expect(first.a).toEqual(fixtureSnapshot)
      expect(first.b).toEqual(fixtureSnapshot)
    }),
  )

  it.live("refresh(true) fetches via HttpClient and updates the cache", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, fixture)
      const state = yield* Ref.make({ ...initialState, body: JSON.stringify(fixture2) })
      const result = yield* provided(
        state,
        cache,
        Effect.gen(function* () {
          const svc = yield* ModelsDev.Service
          const before = yield* svc.get()
          yield* svc.refresh(true)
          const after = yield* svc.get()
          return { before, after }
        }),
      )
      expect(result.before).toEqual(fixtureSnapshot)
      expect(result.after).toEqual(fixture2Snapshot)
      expect(cache.values.get(cacheKey)).toMatchObject({
        body: JSON.stringify(fixture2),
        digest: bodyDigest(JSON.stringify(fixture2)),
      })
      const final = yield* Ref.get(state)
      expect(final.calls.length).toBe(1)
      expect(final.calls[0].url).toContain(ModelsDev.catalogPath)
      expect(final.calls[0].userAgent).toContain("/opencode")
    }),
  )

  it.live("refresh(false) skips fetch when the KV entry is fresh", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, fixture, Date.now() - 1000)
      const state = yield* Ref.make({ ...initialState, body: JSON.stringify(fixture2) })
      yield* provided(
        state,
        cache,
        ModelsDev.Service.use((s) => s.refresh(false)),
      )
      const final = yield* Ref.get(state)
      expect(final.calls).toEqual([])
    }),
  )

  it.live("refresh(false) fetches when the KV entry is stale", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, fixture, Date.now() - 10 * 60 * 1000)
      const state = yield* Ref.make({ ...initialState, body: JSON.stringify(fixture2) })
      const after = yield* provided(
        state,
        cache,
        Effect.gen(function* () {
          const svc = yield* ModelsDev.Service
          const bus = yield* Bus.Service
          const refreshed = yield* bus.subscribe(ModelsDev.Event.Refreshed).pipe(
            Stream.take(1),
            Stream.runCollect,
            Effect.forkScoped,
            Effect.flatMap((fiber) =>
              Effect.gen(function* () {
                yield* Effect.yieldNow
                yield* svc.refresh(false)
                return yield* Fiber.join(fiber)
              }),
            ),
          )
          expect(refreshed.length).toBe(1)
          return yield* svc.get()
        }),
      )
      const final = yield* Ref.get(state)
      expect(final.calls.length).toBe(1)
      expect(after).toEqual(fixture2Snapshot)
      expect(cache.values.get(cacheKey)).toMatchObject({
        body: JSON.stringify(fixture2),
        digest: bodyDigest(JSON.stringify(fixture2)),
      })
    }),
  )

  it.live("refresh publishes Refreshed globally across locations", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, fixture, Date.now() - 10 * 60 * 1000)
      const state = yield* Ref.make({ ...initialState, body: JSON.stringify(fixture2) })
      yield* provided(
        state,
        cache,
        Effect.gen(function* () {
          const svc = yield* ModelsDev.Service
          const bus = yield* Bus.Service
          const refreshed = yield* bus
            .subscribe(ModelsDev.Event.Refreshed)
            .pipe(
              Stream.take(1),
              Stream.runCollect,
              Effect.provideService(
                Location.Service,
                Location.Service.of(location({ directory: AbsolutePath.make("/other-location") })),
              ),
              Effect.forkScoped,
            )
            .pipe(
              Effect.flatMap((fiber) =>
                Effect.gen(function* () {
                  yield* Effect.yieldNow
                  yield* svc
                    .refresh(true)
                    .pipe(
                      Effect.provideService(
                        Location.Service,
                        Location.Service.of(location({ directory: AbsolutePath.make("/initial-location") })),
                      ),
                    )
                  return yield* Fiber.join(fiber)
                }),
              ),
            )
          expect(refreshed.length).toBe(1)
          expect(refreshed[0]?.location).toBeUndefined()
        }),
      )
    }),
  )

  it.live("refresh(false) stays quiet when the fetched body matches the cached digest", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, fixture, Date.now() - 10 * 60 * 1000)
      const body = cache.values.get(cacheKey)
      // The server serves a byte-identical body, so the refresh still hits
      // the network but must only record the check time, not publish Refreshed.
      const state = yield* Ref.make(initialState)
      yield* provided(
        state,
        cache,
        Effect.gen(function* () {
          const svc = yield* ModelsDev.Service
          const bus = yield* Bus.Service
          const event = yield* bus.subscribe(ModelsDev.Event.Refreshed).pipe(
            Stream.take(1),
            Stream.runCollect,
            Effect.forkScoped,
            Effect.flatMap((fiber) =>
              Effect.gen(function* () {
                yield* Effect.yieldNow
                yield* svc.refresh(false)
                return yield* Fiber.join(fiber).pipe(Effect.timeoutOption("50 millis"))
              }),
            ),
          )
          expect(event._tag).toBe("None")
        }),
      )
      const final = yield* Ref.get(state)
      expect(final.calls.length).toBe(1)
      expect(cache.values.get(cacheKey)).toBe(body)
      expect(cache.values.get(metaKey)).toMatchObject({ digest: bodyDigest(JSON.stringify(fixture)) })
      expect(Date.now() - (cache.values.get(metaKey) as { updatedAt: number }).updatedAt).toBeLessThan(60 * 1000)
    }),
  )

  it.live("refresh(false) revalidates with the stored ETag and treats 304 as unchanged", () =>
    Effect.gen(function* () {
      const spans: Tracer.NativeSpan[] = []
      const tracer = Tracer.make({
        span(options) {
          const span = new Tracer.NativeSpan(options)
          spans.push(span)
          return span
        },
      })
      const cache = makeCache()
      const state = yield* Ref.make<MockState>({ ...initialState, etag: 'W/"v1"' })
      const body = yield* provided(
        state,
        cache,
        Effect.gen(function* () {
          const svc = yield* ModelsDev.Service
          yield* svc.refresh(true)
          const meta = cache.values.get(metaKey) as { updatedAt: number }
          cache.values.set(metaKey, { ...meta, updatedAt: Date.now() - 10 * 60 * 1000 })
          const body = cache.values.get(cacheKey)
          yield* Ref.update(state, (s) => ({ ...s, status: 304 }))
          spans.length = 0
          const bus = yield* Bus.Service
          const event = yield* bus.subscribe(ModelsDev.Event.Refreshed).pipe(
            Stream.take(1),
            Stream.runCollect,
            Effect.forkScoped,
            Effect.flatMap((fiber) =>
              Effect.gen(function* () {
                yield* Effect.yieldNow
                yield* svc.refresh(false)
                return yield* Fiber.join(fiber).pipe(Effect.timeoutOption("50 millis"))
              }),
            ),
          )
          expect(event._tag).toBe("None")
          expect(yield* svc.get()).toEqual(fixtureSnapshot)
          return body
        }).pipe(Effect.provideService(Tracer.Tracer, tracer)),
      )
      const final = yield* Ref.get(state)
      expect(final.calls.map((call) => call.ifNoneMatch)).toEqual([undefined, 'W/"v1"'])
      expect(cache.values.get(cacheKey)).toBe(body)
      expect(cache.values.get(metaKey)).toMatchObject({ etag: 'W/"v1"' })
      expect(Date.now() - (cache.values.get(metaKey) as { updatedAt: number }).updatedAt).toBeLessThan(60 * 1000)
      const fetchSpans = spans.filter((span) => span.name === "ModelsDev.fetchApi")
      expect(fetchSpans).toHaveLength(1)
      for (const span of spans.filter((span) => span.name.startsWith("ModelsDev."))) {
        if (span.status._tag === "Ended") {
          expect(Exit.isFailure(span.status.exit)).toBe(false)
        }
      }

      spans.length = 0
      yield* provided(
        state,
        cache,
        Effect.gen(function* () {
          const svc = yield* ModelsDev.Service
          yield* svc.refresh(true)
          expect(yield* svc.get()).toEqual(fixtureSnapshot)
        }).pipe(Effect.provideService(Tracer.Tracer, tracer)),
      )
      const unrequested304 = spans.find((span) => span.name === "ModelsDev.fetchApi")
      expect(unrequested304?.status._tag).toBe("Ended")
      if (unrequested304?.status._tag === "Ended") {
        expect(Exit.isFailure(unrequested304.status.exit)).toBe(true)
      }
    }),
  )

  it.live("frees and ignores catalogs cached under earlier keys", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      for (const old of ["models-dev:catalog", "models-dev:v2:catalog", "models-dev:v3:catalog"]) {
        cache.values.set(old, { updatedAt: Date.now(), digest: "old", body: "{}" })
        cache.values.set(`${old}:meta`, { updatedAt: Date.now(), digest: "old" })
      }
      const state = yield* Ref.make(initialState)
      const snapshots = yield* provided(
        state,
        cache,
        Effect.flatMap(ModelsDev.Service, (svc) => svc.get()),
      )
      expect(snapshots.length).toBeGreaterThan(0)
      expect([...cache.values.keys()]).toEqual([])
    }),
  )

  it.live("refresh(false) republishes once for legacy cache entries without a digest", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      cache.values.set(cacheKey, { updatedAt: Date.now() - 10 * 60 * 1000, body: JSON.stringify(fixture) })
      const state = yield* Ref.make(initialState)
      yield* provided(
        state,
        cache,
        Effect.gen(function* () {
          const svc = yield* ModelsDev.Service
          const bus = yield* Bus.Service
          const refreshed = yield* bus.subscribe(ModelsDev.Event.Refreshed).pipe(
            Stream.take(1),
            Stream.runCollect,
            Effect.forkScoped,
            Effect.flatMap((fiber) =>
              Effect.gen(function* () {
                yield* Effect.yieldNow
                yield* svc.refresh(false)
                return yield* Fiber.join(fiber)
              }),
            ),
          )
          expect(refreshed.length).toBe(1)
        }),
      )
      // The rewritten entry now carries a digest, so later identical bodies stay quiet.
      expect(cache.values.get(cacheKey)).toMatchObject({ digest: bodyDigest(JSON.stringify(fixture)) })
    }),
  )

  it.live("refresh swallows HTTP errors and leaves cache intact", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, fixture)
      const state = yield* Ref.make({ ...initialState, status: 500, body: "boom" })
      const result = yield* provided(
        state,
        cache,
        Effect.gen(function* () {
          const svc = yield* ModelsDev.Service
          yield* svc.refresh(true)
          return yield* svc.get()
        }),
      )
      expect(result).toEqual(fixtureSnapshot)
      // retryTransient retries 5xx, so calls may be > 1.
      const final = yield* Ref.get(state)
      expect(final.calls.length).toBeGreaterThanOrEqual(1)
    }),
  )

  it.effect("refresh() hands its parsed catalog to get() without rereading KV and drops retired slots", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const state = yield* Ref.make<MockState>({ ...initialState, body: JSON.stringify(fixture), etag: 'W/"v1"' })
      yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        yield* svc.get(false)
        yield* svc.get(true)
        // First refresh keeps only speeds=true active; speeds=false retires.
        yield* svc.refresh(true)
        yield* svc.get(true)

        yield* Ref.update(state, (s) => ({ ...s, body: JSON.stringify(fixture2), etag: 'W/"v2"' }))
        yield* svc.refresh(true)
        cache.reads.length = 0
        expect(yield* svc.get(true)).toEqual(fixture2Snapshot)
        expect(cache.reads.filter((key) => key === cacheKey)).toHaveLength(0)
        // Pending was released, so a cold read of the retired slot falls through to KV.
        expect(yield* svc.get(false)).toEqual(fixture2Snapshot)
        expect(cache.reads.filter((key) => key === cacheKey)).toHaveLength(1)

        // An unchanged 304 poll also clears any unconsumed pending catalog.
        yield* Ref.update(state, (s) => ({ ...s, body: JSON.stringify(fixture), etag: 'W/"v3"' }))
        yield* svc.refresh(true)
        yield* TestClock.adjust("6 minutes")
        yield* Ref.update(state, (s) => ({ ...s, status: 304 }))
        yield* svc.refresh(false)
        cache.reads.length = 0
        expect(yield* svc.get(true)).toEqual(fixtureSnapshot)
        expect(cache.reads.filter((key) => key === cacheKey)).toHaveLength(1)
      }).pipe(Effect.provide(buildLayer(state, cache)))
    }),
  )

  it.effect("refresh() serves the new catalog and keeps TTL/ETag in memory when KV writes fail", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const state = yield* Ref.make<MockState>({ ...initialState, body: JSON.stringify(fixture2), etag: 'W/"v2"' })
      yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        yield* svc.get(false)
        yield* svc.get(true)
        yield* svc.refresh(true)
        expect(yield* svc.get(false)).toEqual(fixture2Snapshot)
        expect(yield* svc.get(true)).toEqual(fixture2Snapshot)
        expect(cache.values.size).toBe(0)

        yield* svc.refresh(false)
        expect((yield* Ref.get(state)).calls).toHaveLength(1)

        yield* TestClock.adjust("6 minutes")
        yield* Ref.update(state, (s) => ({ ...s, status: 304 }))
        yield* svc.refresh(false)
        expect(yield* svc.get(false)).toEqual(fixture2Snapshot)
      }).pipe(Effect.provide(buildLayer(state, cache, { fetch: false }, true)))

      expect((yield* Ref.get(state)).calls.map((call) => call.ifNoneMatch)).toEqual([undefined, 'W/"v2"'])
    }),
  )

  it.effect("compileModelsSnapshot round-trips the committed snapshot with full parity for both speeds views", () =>
    Effect.gen(function* () {
      const raw = yield* Effect.promise(() => Bun.file(committedSnapshot).text())
      const compiled = yield* Effect.promise(() => compileModelsSnapshot(raw))
      const [expectedBase, actualBase, expectedSpeeds, actualSpeeds] = yield* Effect.all([
        ModelsDev.decodeSnapshot(raw, false),
        ModelsDev.decodeCompiledSnapshot(compiled, false),
        ModelsDev.decodeSnapshot(raw, true),
        ModelsDev.decodeCompiledSnapshot(compiled, true),
      ])
      expect(actualBase).toEqual(expectedBase)
      expect(actualSpeeds).toEqual(expectedSpeeds)

      // Per-provider compiled snapshot stores only headers in index and sparse speed overrides.
      const headers = yield* ModelsDev.decodeCompiledHeaders(compiled)
      expect(headers.map((header) => header.info.id)).toEqual(expectedBase.map((snapshot) => snapshot.info.id))
      expect(Object.keys(compiled.base).length).toBe(expectedBase.length)
      expect(Object.keys(compiled.speeds).length).toBeLessThan(expectedBase.length)

      const opencodeID = Provider.ID.make("opencode")
      const opencodeModels = yield* ModelsDev.decodeCompiledProviderModels(compiled, opencodeID, true)
      expect(opencodeModels).toEqual(expectedSpeeds.find((snapshot) => snapshot.info.id === opencodeID)?.models)
      expect(yield* ModelsDev.decodeCompiledProviderModels(compiled, "nonexistent-provider", false)).toBeUndefined()
    }),
  )

  it.effect("decodeCompiledSnapshot applies date-scoped multipliers for the requested UTC day", () =>
    Effect.gen(function* () {
      const catalog = JSON.stringify({
        acme: {
          ...fixture.acme,
          models: {
            "acme-1": sourceModel("acme-1", {
              capabilities: {
                tools: { supported: true },
                reasoning: { supported: false },
                temperature: true,
                service_tier: ["priority", "ultrafast"],
              },
              cost: {
                text: { input: { price: 2 }, output: { price: 10 } },
                multipliers: [
                  { when: { service_tier: { equals: "ultrafast" }, date: { lt: "2027-03-01" } }, factor: { text: 3 } },
                  {
                    when: { service_tier: { equals: "ultrafast" }, date: { gte: "2027-03-01", lt: "2027-06-01" } },
                    factor: { text: 6 },
                  },
                ],
              },
              experimental: { modes: { ultrafast: { body: { service_tier: "ultrafast" } } } },
            }),
          },
        },
      })
      const compiled = yield* Effect.promise(() => compileModelsSnapshot(catalog))
      const priceFor = (snapshots: readonly ModelsDev.Snapshot[]) =>
        snapshots[0]?.models.find((model) => model.id === "acme-1-ultrafast")?.cost[0]?.input

      for (const speeds of [false, true]) {
        const promo = yield* ModelsDev.decodeCompiledSnapshot(compiled, speeds, "2027-02-28")
        const standard = yield* ModelsDev.decodeCompiledSnapshot(compiled, speeds, "2027-03-01")
        const fallback = yield* ModelsDev.decodeCompiledSnapshot(compiled, speeds, "2027-06-01")
        expect(priceFor(promo)).toBe(Money.USDPerMillionTokens.make(6))
        expect(priceFor(standard)).toBe(Money.USDPerMillionTokens.make(12))
        expect(priceFor(fallback)).toBe(Money.USDPerMillionTokens.make(2))
      }
    }),
  )

  it.effect("refresh() ignores an empty catalog and skips If-None-Match without a digest", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, fixture, 0)
      const state = yield* Ref.make<MockState>({ ...initialState, body: "{}" })

      yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        yield* TestClock.adjust("6 minutes")
        yield* svc.refresh(false)
        expect((yield* Ref.get(state)).calls).toHaveLength(1)
        expect(yield* svc.get()).toEqual(fixtureSnapshot)

        cache.values.set(metaKey, { updatedAt: 0, etag: 'W/"orphan"' })
        yield* Ref.update(state, (s) => ({ ...s, calls: [], body: JSON.stringify(fixture2) }))
        yield* svc.refresh(false)
        expect((yield* Ref.get(state)).calls.map((call) => call.ifNoneMatch)).toEqual([undefined])
        expect(yield* svc.get()).toEqual(fixture2Snapshot)
      }).pipe(Effect.provide(buildLayer(state, cache)))
    }),
  )
})

describe("ModelsDev Service (sparse)", () => {
  const sparsePrefix = "models-dev:v5"
  const sparseIndexKey = `${sparsePrefix}:index`
  const sparseMetaKey = `${sparsePrefix}:index:meta`

  type ProviderSource = {
    id: string
    name: string
    env: string[]
    models: Record<string, ReturnType<typeof sourceModel>>
  }

  const makeSparseServer = (
    initialProviders: Record<string, ProviderSource>,
    options: { indexEtag?: string; index404?: boolean; emptyIndex?: boolean } = {},
  ) => {
    const providers = { ...initialProviders }
    let indexEtag = options.indexEtag ?? 'W/"idx-1"'
    let index304 = false
    let index404 = options.index404 ?? false
    let emptyIndex = options.emptyIndex ?? false
    const shardEtags = new Map<string, string>()
    const calls: Array<{ url: string; ifNoneMatch?: string }> = []

    const buildIndex = () => {
      if (emptyIndex) return JSON.stringify({ version: 1, providers: {} })
      const entries: Record<string, unknown> = {}
      for (const [id, provider] of Object.entries(providers)) {
        const json = JSON.stringify(provider)
        const types = [...new Set(Object.values(provider.models).map((m) => String(m.type)))].sort()
        entries[id] = {
          id: provider.id,
          name: provider.name,
          env: provider.env,
          hash: bodyDigest(json).slice(0, 16),
          bytes: Buffer.byteLength(json, "utf8"),
          model_count: Object.keys(provider.models).length,
          types,
        }
      }
      return JSON.stringify({ version: 1, providers: entries })
    }

    const client = HttpClient.make((request) =>
      Effect.sync(() => {
        const ifNoneMatch = request.headers["if-none-match"]
        calls.push({ url: request.url, ifNoneMatch })
        const url = new URL(request.url)
        if (url.pathname === "/experimental/v2.0/index.json") {
          if (index404) return HttpClientResponse.fromWeb(request, new Response(null, { status: 404 }))
          if (index304 && ifNoneMatch === indexEtag) {
            return HttpClientResponse.fromWeb(request, new Response(null, { status: 304, headers: { etag: indexEtag } }))
          }
          return HttpClientResponse.fromWeb(
            request,
            new Response(buildIndex(), { status: 200, headers: { etag: indexEtag } }),
          )
        }
        const match = url.pathname.match(/^\/experimental\/v2\.0\/providers\/(.+)\.json$/)
        if (match) {
          const id = decodeURIComponent(match[1]!)
          const provider = providers[id]
          if (!provider) {
            return HttpClientResponse.fromWeb(
              request,
              new Response(JSON.stringify({ error: "Provider not found" }), { status: 404 }),
            )
          }
          const body = JSON.stringify(provider)
          const hash = bodyDigest(body).slice(0, 16)
          const etag = shardEtags.get(id) ?? `W/"${hash}"`
          if (ifNoneMatch && ifNoneMatch === etag) {
            return HttpClientResponse.fromWeb(request, new Response(null, { status: 304, headers: { etag } }))
          }
          return HttpClientResponse.fromWeb(request, new Response(body, { status: 200, headers: { etag } }))
        }
        if (url.pathname === "/experimental/v2.0/api.json") {
          return HttpClientResponse.fromWeb(
            request,
            new Response(JSON.stringify(providers), { status: 200, headers: { etag: 'W/"monolith"' } }),
          )
        }
        return HttpClientResponse.fromWeb(request, new Response(null, { status: 404 }))
      }),
    )

    return {
      client,
      calls,
      providers,
      setIndexEtag: (etag: string) => (indexEtag = etag),
      setIndex304: (value: boolean) => (index304 = value),
      setEmptyIndex: (value: boolean) => (emptyIndex = value),
    }
  }

  const buildSparseLayer = (
    client: HttpClient.HttpClient,
    cache: MockCache,
    options: ModelsDev.Options = { fetch: true, poll: false, snapshot: true },
    failWrite = false,
  ) =>
    Layer.fresh(
      AppNodeBuilder.build(LayerNode.group([ModelsDev.node, Bus.node]), [
        ModelsDev.node.replace(ModelsDev.configured(options)),
        LayerNodePlatform.httpClient.replace(Layer.succeed(HttpClient.HttpClient, client)),
        KV.node.replace(makeMockKV(cache, failWrite)),
      ]),
    ).pipe(Layer.provide(Layer.succeed(Flag.Overrides, "models_dev_sparse")))

  it.effect("polls index.json, fetches only active changed shards, caches v5 rows, and removes legacy v4", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      writeCache(cache, fixture)
      const anthropicV1: ProviderSource = {
        id: "anthropic",
        name: "Anthropic",
        env: ["ANTHROPIC_API_KEY"],
        models: { "claude-test-1": sourceModel("claude-test-1", { name: "Claude Test 1" }) },
      }
      const deepinfraV1: ProviderSource = {
        id: "deepinfra",
        name: "DeepInfra",
        env: ["DEEPINFRA_API_KEY"],
        models: { "di-1": sourceModel("di-1", { name: "DI 1" }) },
      }
      const server = makeSparseServer({ anthropic: anthropicV1, deepinfra: deepinfraV1 })

      yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        const bus = yield* Bus.Service
        // Hydrate only anthropic before refresh; deepinfra stays inactive.
        const anthropicID = Provider.ID.make("anthropic")
        const initial = yield* svc.models!(new Set([anthropicID]), false)
        expect(initial.get(anthropicID)?.length).toBeGreaterThan(0)
        expect(server.calls).toEqual([])

        // Refresh fetches index.json + ONLY active anthropic.json (not deepinfra.json).
        yield* svc.refresh(true)
        const paths = server.calls.map((call) => new URL(call.url).pathname)
        expect(paths).toEqual(["/experimental/v2.0/index.json", "/experimental/v2.0/providers/anthropic.json"])
        expect(cache.values.has(cacheKey)).toBe(false)
        expect(cache.values.has(sparseIndexKey)).toBe(true)
        expect(cache.values.has(`${sparsePrefix}:provider:anthropic`)).toBe(true)
        expect(cache.values.has(`${sparsePrefix}:provider:deepinfra`)).toBe(false)

        const updated = yield* svc.models!(new Set([anthropicID]), false)
        expect(updated.get(anthropicID)?.map((m) => m.id)).toEqual([Model.ID.make("claude-test-1")])

        const refreshedEvents: unknown[] = []
        yield* bus.subscribe(ModelsDev.Event.Refreshed).pipe(
          Stream.runForEach((event) => Effect.sync(() => refreshedEvents.push(event))),
          Effect.forkScoped({ startImmediately: true }),
        )

        // 304 on index.json stays quiet: 0 shard fetches, 0 Refreshed events.
        yield* svc.headers!(false)
        server.calls.length = 0
        server.setIndex304(true)
        yield* TestClock.adjust("6 minutes")
        yield* svc.refresh(false)
        yield* Effect.yieldNow
        expect(refreshedEvents).toEqual([])
        expect(server.calls.map((c) => [new URL(c.url).pathname, c.ifNoneMatch])).toEqual([
          ["/experimental/v2.0/index.json", 'W/"idx-1"'],
        ])

        // Changing only inactive deepinfra updates v5:index without fetching deepinfra.json or publishing Refreshed.
        server.calls.length = 0
        server.setIndex304(false)
        server.setIndexEtag('W/"idx-2"')
        server.providers.deepinfra = {
          ...deepinfraV1,
          models: {
            ...deepinfraV1.models,
            "di-2": sourceModel("di-2", { name: "DI 2" }),
          },
        }
        yield* TestClock.adjust("6 minutes")
        yield* svc.refresh(false)
        yield* Effect.yieldNow
        expect(refreshedEvents).toEqual([])
        expect(server.calls.map((c) => new URL(c.url).pathname)).toEqual(["/experimental/v2.0/index.json"])
        expect(cache.values.has(`${sparsePrefix}:provider:deepinfra`)).toBe(false)

        // When deepinfra later becomes active, models() fetches ONLY deepinfra.json on demand.
        server.calls.length = 0
        const deepinfraID = Provider.ID.make("deepinfra")
        const diModels = yield* svc.models!(new Set([deepinfraID]), false)
        expect(diModels.get(deepinfraID)?.map((m) => m.id).sort()).toEqual([
          Model.ID.make("di-1"),
          Model.ID.make("di-2"),
        ])
        expect(server.calls.map((c) => new URL(c.url).pathname)).toEqual(["/experimental/v2.0/providers/deepinfra.json"])
      }).pipe(Effect.provide(buildSparseLayer(server.client, cache)))

      // Warm boot reuses cached v5 index + per-provider shards with zero HTTP calls.
      server.calls.length = 0
      yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        const anthropicID = Provider.ID.make("anthropic")
        const loaded = yield* svc.models!(new Set([anthropicID]), false)
        expect(loaded.get(anthropicID)?.map((m) => m.id)).toEqual([Model.ID.make("claude-test-1")])
        expect(server.calls).toEqual([])
      }).pipe(Effect.provide(buildSparseLayer(server.client, cache)))
    }),
  )

  it.effect("discovers brand-new providers and updates OpenAI subscriptions from hidden shards", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const server = makeSparseServer({
        openai: {
          id: "openai",
          name: "OpenAI",
          env: ["OPENAI_API_KEY"],
          models: { "gpt-new": sourceModel("gpt-new", { name: "GPT New" }) },
        },
        "openai-codex": {
          id: "openai-codex",
          name: "OpenAI Codex",
          env: ["CHATGPT_ACCESS_TOKEN"],
          models: { "gpt-codex-9": sourceModel("gpt-codex-9", { name: "GPT Codex 9" }) },
        },
        newcloud: {
          id: "newcloud",
          name: "NewCloud",
          env: ["NEWCLOUD_API_KEY"],
          models: { "nc-1": sourceModel("nc-1", { name: "NC 1" }) },
        },
      })

      yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        yield* svc.refresh(true)
        const headers = yield* svc.headers!(false)
        const ids = headers.map((header) => header.info.id)
        expect(ids).toContain(Provider.ID.make("newcloud"))
        expect(ids).not.toContain(Provider.ID.make("openai-codex"))
        const openai = headers.find((header) => header.info.id === Provider.ID.openai)
        expect(openai?.subscriptions?.["openai-codex"]).toEqual(["gpt-codex-9"])
      }).pipe(Effect.provide(buildSparseLayer(server.client, cache)))
    }),
  )

  it.effect("falls back to monolith api.json when mirror returns 404 for index.json", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const server = makeSparseServer(
        {
          acme: {
            id: "acme",
            name: "Acme",
            env: ["ACME_API_KEY"],
            models: { "acme-1": sourceModel("acme-1", { name: "Acme One" }) },
          },
        },
        { index404: true },
      )

      yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        yield* svc.refresh(true)
        const all = yield* svc.get(false)
        expect(all.map((snapshot) => snapshot.info.id)).toEqual([Provider.ID.make("acme")])
        expect(server.calls.map((c) => new URL(c.url).pathname)).toEqual([
          "/experimental/v2.0/index.json",
          "/experimental/v2.0/api.json",
        ])
      }).pipe(Effect.provide(buildSparseLayer(server.client, cache, { url: "https://mirror.example", fetch: true, poll: false, snapshot: false })))
    }),
  )

  it.effect("ignores empty index.json and survives KV write failures", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const server = makeSparseServer(
        {
          anthropic: {
            id: "anthropic",
            name: "Anthropic",
            env: ["ANTHROPIC_API_KEY"],
            models: { "claude-mem": sourceModel("claude-mem", { name: "Claude Mem" }) },
          },
        },
        { emptyIndex: true },
      )

      yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        const anthropicID = Provider.ID.make("anthropic")
        yield* svc.models!(new Set([anthropicID]), false)
        yield* svc.refresh(true)
        // Empty index was ignored, so bundled anthropic remains intact.
        expect((yield* svc.models!(new Set([anthropicID]), false)).get(anthropicID)?.length).toBeGreaterThan(0)

        // Valid index succeeds in memory even when KV writes fail.
        server.setEmptyIndex(false)
        yield* svc.refresh(true)
        expect((yield* svc.models!(new Set([anthropicID]), false)).get(anthropicID)?.map((m) => m.id)).toEqual([
          Model.ID.make("claude-mem"),
        ])
        expect(cache.values.size).toBe(0)
      }).pipe(Effect.provide(buildSparseLayer(server.client, cache, { fetch: true, poll: false, snapshot: true }, true)))
    }),
  )

  it.effect("refreshProvider() fetches a single shard in 1 request, enforces cooldown, and respects fetch: false", () =>
    Effect.gen(function* () {
      const cache = makeCache()
      const server = makeSparseServer({
        anthropic: {
          id: "anthropic",
          name: "Anthropic",
          env: ["ANTHROPIC_API_KEY"],
          models: { "claude-launch": sourceModel("claude-launch", { name: "Claude Launch" }) },
        },
      })

      // Respects fetch: false when force is not set.
      yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        expect(yield* svc.refreshProvider!(Provider.ID.make("anthropic"))).toBe(false)
        expect(server.calls).toEqual([])
      }).pipe(Effect.provide(buildSparseLayer(server.client, cache, { fetch: false, poll: false, snapshot: true })))

      // With fetch: true, fetches ONLY anthropic.json (1 request), updates models, and throttles repeats.
      yield* Effect.gen(function* () {
        const svc = yield* ModelsDev.Service
        const anthropicID = Provider.ID.make("anthropic")
        const changed = yield* svc.refreshProvider!(anthropicID)
        expect(changed).toBe(true)
        expect(server.calls.map((c) => new URL(c.url).pathname)).toEqual(["/experimental/v2.0/providers/anthropic.json"])
        const loaded = yield* svc.models!(new Set([anthropicID]), false)
        expect(loaded.get(anthropicID)?.map((m) => m.id)).toEqual([Model.ID.make("claude-launch")])

        // Within 60s cooldown -> no HTTP call.
        server.calls.length = 0
        expect(yield* svc.refreshProvider!(anthropicID)).toBe(false)
        expect(server.calls).toEqual([])

        // After 60s -> revalidates with ETag and gets 304 -> returns false.
        yield* TestClock.adjust("61 seconds")
        expect(yield* svc.refreshProvider!(anthropicID)).toBe(false)
        expect(server.calls).toHaveLength(1)
        expect(server.calls[0]?.ifNoneMatch).toBeDefined()
        expect(cache.values.has(sparseMetaKey)).toBe(false)
      }).pipe(Effect.provide(buildSparseLayer(server.client, cache, { fetch: true, poll: false, snapshot: true })))
    }),
  )
})
