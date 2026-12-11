import { describe, expect } from "bun:test"
import path from "node:path"
import { gen, property } from "@anomaly/tear/pbt"
import { propTest } from "@anomaly/tear/pbt/bun"
import { Effect } from "effect"
import { Model } from "@opencode/core/model"
import { ModelResolver } from "@opencode/core/model-resolver"
import { ModelsDev } from "@opencode/core/models-dev"
import { Provider } from "@opencode/core/provider"
import { it } from "./lib/effect"

function validModel(id: string, overrides: Record<string, unknown> = {}) {
  return {
    id,
    type: "chat",
    name: `Model ${id}`,
    release_date: "2026-01-01",
    modalities: { input: ["text"], output: ["text"] },
    capabilities: { tools: { supported: true }, reasoning: { supported: false } },
    limit: { context: 128_000, output: 8192 },
    cost: { text: { input: { price: 1 }, output: { price: 2 } } },
    api: {
      "chat-completions": {
        base_url: "https://api.healthy.test/v1",
        sdk: { opencodeai: "@opencode/ai/providers/openai-compatible" },
      },
    },
    ...overrides,
  }
}

function healthyProvider(id = "healthy", models: Record<string, unknown> = { good: validModel("good") }) {
  return {
    id,
    name: `Provider ${id}`,
    env: [`${id.toUpperCase()}_API_KEY`],
    models,
  }
}

const decodeBoth = (catalog: Record<string, unknown>) =>
  Effect.gen(function* () {
    const text = JSON.stringify(catalog)
    const snapshots = yield* ModelsDev.decodeSnapshot(text)
    const compiled = yield* ModelsDev.decodeSnapshotForCompile(text)
    return { snapshots, compiled }
  })

describe("ModelsDev catalog resilience", () => {
  it.effect("handles unknown API names, missing/empty api, and missing/unknown recommended_api without poisoning other models", () =>
    Effect.gen(function* () {
      const baseline = yield* ModelsDev.decodeSnapshot(JSON.stringify({ healthy: healthyProvider() }))
      const { snapshots, compiled } = yield* decodeBoth({
        healthy: healthyProvider("healthy", {
          good: validModel("good"),
          "unknown-api-only": validModel("unknown-api-only", {
            api: { "future-protocol-v9": { base_url: "https://future.test/v1", sdk: {} } },
          }),
          "unknown-api-plus-valid": validModel("unknown-api-plus-valid", {
            recommended_api: "future-protocol-v9",
            api: {
              "future-protocol-v9": { base_url: "https://future.test/v1", sdk: {} },
              "chat-completions": {
                base_url: "https://api.healthy.test/v1",
                sdk: { opencodeai: "@opencode/ai/providers/openai-compatible" },
              },
            },
          }),
          "missing-api": (() => {
            const { api: _, ...rest } = validModel("missing-api")
            return rest
          })(),
          "empty-api": validModel("empty-api", { api: {} }),
          "missing-recommended-api": validModel("missing-recommended-api", { recommended_api: "does-not-exist" }),
          "non-string-recommended-api": validModel("non-string-recommended-api", { recommended_api: { nested: 1 } }),
        }),
        other: healthyProvider("other"),
      })

      const healthy = snapshots.find((s) => s.info.id === Provider.ID.make("healthy"))
      const other = snapshots.find((s) => s.info.id === Provider.ID.make("other"))
      expect(healthy?.models.map((m) => String(m.id))).toEqual([
        "good",
        "unknown-api-plus-valid",
        "missing-recommended-api",
        "non-string-recommended-api",
      ])
      expect(healthy?.models.find((m) => m.id === Model.ID.make("good"))).toEqual(baseline[0]?.models[0])
      expect(other?.models.map((m) => String(m.id))).toEqual(["good"])
      expect(compiled.snapshots.length).toBe(snapshots.length)
    }),
  )

  it.effect("skips unknown model types and unshipped @opencode/ai entrypoints while keeping unknown aisdk packages non-fatal", () =>
    Effect.gen(function* () {
      const baseline = yield* ModelsDev.decodeSnapshot(JSON.stringify({ healthy: healthyProvider() }))
      const { snapshots } = yield* decodeBoth({
        healthy: healthyProvider("healthy", {
          good: validModel("good"),
          "future-type": validModel("future-type", { type: "hologram" }),
          "unshipped-opencode": validModel("unshipped-opencode", {
            api: {
              "future-api": {
                base_url: "https://future.test/v1",
                sdk: { opencodeai: "@opencode/ai/providers/future-vendor/v9" },
              },
            },
          }),
          "unknown-aisdk": validModel("unknown-aisdk", {
            api: {
              "chat-completions": {
                base_url: "https://aisdk.test/v1",
                sdk: { aisdk: "@acme/unreleased-ai-sdk-provider" },
              },
            },
          }),
        }),
      })
      const healthy = snapshots.find((s) => s.info.id === Provider.ID.make("healthy"))
      expect(healthy?.models.map((m) => String(m.id))).toEqual(["good", "unknown-aisdk"])
      expect(healthy?.models[0]).toEqual(baseline[0]?.models[0])
      const aisdkModel = healthy?.models.find((m) => m.id === Model.ID.make("unknown-aisdk"))
      expect(aisdkModel?.package).toBe("aisdk:@acme/unreleased-ai-sdk-provider")
      // Resolving the unknown AI SDK model without loadAISDK returns a typed UnsupportedPackageError, never throws.
      if (aisdkModel) {
        const result = yield* Effect.exit(ModelResolver.fromCatalogModel(aisdkModel))
        expect(result._tag).toBe("Failure")
      }
    }),
  )

  it.effect("skips models with missing/malformed cost, limit, modalities, capabilities, wrong value types, or invalid promo dates without throwing", () =>
    Effect.gen(function* () {
      const baseline = yield* ModelsDev.decodeSnapshot(JSON.stringify({ healthy: healthyProvider() }))
      const { snapshots, compiled } = yield* decodeBoth({
        healthy: healthyProvider("healthy", {
          good: validModel("good"),
          "missing-cost": (() => {
            const { cost: _, ...rest } = validModel("missing-cost")
            return rest
          })(),
          "malformed-cost": validModel("malformed-cost", { cost: { text: { input: { price: "free" } } } }),
          "invalid-promo-date": validModel("invalid-promo-date", {
            cost: {
              text: { input: { price: 2 }, output: { price: 4 } },
              multipliers: [{ when: { date: { lte: "not-a-date" } }, factor: 0.5 }],
            },
          }),
          "missing-limit": (() => {
            const { limit: _, ...rest } = validModel("missing-limit")
            return rest
          })(),
          "malformed-limit": validModel("malformed-limit", { limit: { context: "128k" } }),
          "missing-modalities": (() => {
            const { modalities: _, ...rest } = validModel("missing-modalities")
            return rest
          })(),
          "malformed-modalities": validModel("malformed-modalities", { modalities: { input: null, output: [123] } }),
          "missing-capabilities": (() => {
            const { capabilities: _, ...rest } = validModel("missing-capabilities")
            return rest
          })(),
          "malformed-capabilities": validModel("malformed-capabilities", {
            capabilities: { tools: "yes", reasoning: null },
          }),
          "wrong-types": {
            id: 42,
            type: null,
            name: ["bad"],
            release_date: null,
            modalities: null,
            capabilities: null,
            api: null,
          },
          "null-entry": null,
          "extra-fields": validModel("extra-fields", {
            future_top_level: { nested: [1, 2, 3] },
            capabilities: {
              tools: { supported: true, future_tool_flag: true },
              reasoning: { supported: false, future_reasoning: "x" },
              future_cap: 99,
            },
            api: {
              "chat-completions": {
                base_url: "https://api.healthy.test/v1",
                sdk: { opencodeai: "@opencode/ai/providers/openai-compatible", future_sdk: "foo" },
                future_api_field: true,
              },
            },
          }),
        }),
      })
      const healthy = snapshots.find((s) => s.info.id === Provider.ID.make("healthy"))
      expect(healthy?.models.map((m) => String(m.id))).toEqual([
        "good",
        "missing-cost",
        "invalid-promo-date",
        "missing-limit",
        "extra-fields",
      ])
      expect(healthy?.models[0]).toEqual(baseline[0]?.models[0])
      expect(compiled.snapshots.length).toBe(1)
    }),
  )

  it.effect("handles duplicate model IDs, empty providers, providers with no models, and v1/v2 mixups without poisoning healthy providers", () =>
    Effect.gen(function* () {
      const baseline = yield* ModelsDev.decodeSnapshot(JSON.stringify({ healthy: healthyProvider() }))
      const { snapshots } = yield* decodeBoth({
        healthy: healthyProvider("healthy", { good: validModel("good") }),
        "dup-provider": healthyProvider("dup-provider", {
          first: validModel("same-id"),
          second: validModel("same-id", { name: "Second Copy" }),
        }),
        "empty-provider": {},
        "null-provider": null,
        "no-models-provider": { id: "no-models", name: "No Models", env: [], models: {} },
        // A v1 provider mixed into a v2 catalog must NOT poison v2 providers!
        "legacy-v1": {
          id: "legacy-v1",
          name: "Legacy V1",
          env: ["LEGACY_API_KEY"],
          npm: "@ai-sdk/openai-compatible",
          api: "https://v1.test/v1",
          models: {
            "v1-model": {
              id: "v1-model",
              name: "V1 Model",
              release_date: "2026-01-01",
              tool_call: true,
              reasoning: false,
            },
          },
        },
      })
      const healthy = snapshots.find((s) => s.info.id === Provider.ID.make("healthy"))
      const v1 = snapshots.find((s) => s.info.id === Provider.ID.make("legacy-v1"))
      const dup = snapshots.find((s) => s.info.id === Provider.ID.make("dup-provider"))
      expect(healthy).toEqual(baseline[0])
      expect(v1?.models.map((m) => String(m.id))).toEqual(["v1-model"])
      expect(dup?.models.length).toBeGreaterThanOrEqual(1)
      expect(snapshots.find((s) => s.info.id === Provider.ID.make("no-models"))).toBeUndefined()
    }),
  )
})

// --- Property test with @anomaly/tear/pbt over real snapshot.txt ---
const realSnapshotText = await Bun.file(path.join(import.meta.dir, "../src/models-dev/snapshot.txt")).text()
const realCatalog = JSON.parse(realSnapshotText) as Record<string, Record<string, unknown>>
const realProviderKeys = Object.keys(realCatalog).filter(
  (key) => key !== "openai-codex" && key !== "openai-chatgpt",
)
// Pre-compute clean reference decode for a representative pool of real providers.
const corePool = [
  "openai",
  "anthropic",
  "google",
  "google-vertex",
  "amazon-bedrock",
  "azure",
  "openrouter",
  "opencode",
].filter((key) => key in realCatalog)
const fullPool = [...new Set([...corePool, ...realProviderKeys.slice(0, 24)])]
const referenceByProvider = new Map(
  Effect.runSync(
    ModelsDev.decodeSnapshot(JSON.stringify(Object.fromEntries(fullPool.map((k) => [k, realCatalog[k]])))),
  ).map((s) => [String(s.info.id), s]),
)

type MutationKind =
  | "delete-key"
  | "rename-key"
  | "swap-type"
  | "inject-unknown-api"
  | "inject-unknown-type"
  | "corrupt-cost-date"
  | "corrupt-api-null"
  | "add-v1-npm"
  | "corrupt-provider"
  | "corrupt-modes"
  | "corrupt-service-tiers"

const mutationGen = gen.record({
  providerIdx: gen.int({ min: 0, max: fullPool.length - 1 }),
  modelIdx: gen.int({ min: 0, max: 1000 }),
  kind: gen.constantFrom<MutationKind>(
    "delete-key",
    "rename-key",
    "swap-type",
    "inject-unknown-api",
    "inject-unknown-type",
    "corrupt-cost-date",
    "corrupt-api-null",
    "add-v1-npm",
    "corrupt-provider",
    "corrupt-modes",
    "corrupt-service-tiers",
  ),
  fieldIdx: gen.int({ min: 0, max: 10 }),
})

const MODEL_FIELDS = [
  "id",
  "type",
  "name",
  "release_date",
  "modalities",
  "capabilities",
  "limit",
  "cost",
  "api",
  "recommended_api",
  "experimental",
] as const

function applyMutation(
  catalog: Record<string, unknown>,
  mutation: { readonly providerIdx: number; readonly modelIdx: number; readonly kind: MutationKind; readonly fieldIdx: number },
  mutatedProviders: Set<string>,
) {
  const providerKey = fullPool[mutation.providerIdx]
  if (!providerKey) return
  const provider = catalog[providerKey] as Record<string, unknown> | undefined
  if (!provider || typeof provider !== "object") return
  mutatedProviders.add(providerKey)
  if (mutation.kind === "add-v1-npm") {
    provider.npm = "@ai-sdk/openai-compatible"
    return
  }
  if (mutation.kind === "corrupt-provider") {
    catalog[providerKey] = mutation.fieldIdx % 3 === 0 ? null : mutation.fieldIdx % 3 === 1 ? {} : { ...provider, models: null }
    return
  }
  const models = provider.models as Record<string, Record<string, unknown>> | undefined
  if (!models || typeof models !== "object") return
  const modelKeys = Object.keys(models)
  if (modelKeys.length === 0) return
  const modelKey = modelKeys[mutation.modelIdx % modelKeys.length]
  const model = models[modelKey]
  if (!model || typeof model !== "object") return
  const field = MODEL_FIELDS[mutation.fieldIdx % MODEL_FIELDS.length]
  if (mutation.kind === "delete-key") {
    delete model[field]
    return
  }
  if (mutation.kind === "rename-key") {
    const val = model[field]
    delete model[field]
    model[`renamed_${field}`] = val
    return
  }
  if (mutation.kind === "swap-type") {
    model[field] = mutation.fieldIdx % 3 === 0 ? null : mutation.fieldIdx % 3 === 1 ? 12345 : ["wrong"]
    return
  }
  if (mutation.kind === "inject-unknown-api") {
    model.recommended_api = "unknown-future-api"
    const api = (model.api && typeof model.api === "object" ? model.api : {}) as Record<string, unknown>
    api["unknown-future-api"] = {
      base_url: "https://future.invalid/v1",
      sdk: { opencodeai: "@opencode/ai/providers/nonexistent/future" },
    }
    model.api = api
    return
  }
  if (mutation.kind === "inject-unknown-type") {
    model.type = "unknown-future-modality"
    return
  }
  if (mutation.kind === "corrupt-cost-date") {
    model.cost = {
      text: { input: { price: 1 }, output: { price: 2 } },
      multipliers: [{ when: { date: { lte: "not-a-valid-date" } }, factor: 0.5 }],
    }
    return
  }
  if (mutation.kind === "corrupt-modes") {
    model.experimental = { modes: { bad: { cost: "invalid", body: "not-an-object" }, weird: null } }
    return
  }
  if (mutation.kind === "corrupt-service-tiers") {
    const caps = (model.capabilities && typeof model.capabilities === "object" ? model.capabilities : {}) as Record<string, unknown>
    model.capabilities = { ...caps, service_tier: ["priority", "future-tier", ""] }
    return
  }
  model.api = null
}

describe("ModelsDev property resilience (tear/pbt)", () => {
  propTest(
    "mutating random providers and models in snapshot.txt never crashes decoding or poisons unmutated providers",
    { seed: 20261211, maxRuns: 30 },
    () =>
      property(gen.array(mutationGen, { minLength: 1, maxLength: 8 }), (mutations) => {
        const subset: Record<string, unknown> = {}
        for (const key of fullPool) subset[key] = structuredClone(realCatalog[key])
        const mutatedProviders = new Set<string>()
        for (const mutation of mutations) applyMutation(subset, mutation, mutatedProviders)

        const text = JSON.stringify(subset)
        const decoded = Effect.runSync(ModelsDev.decodeSnapshot(text))
        const compiled = Effect.runSync(ModelsDev.decodeSnapshotForCompile(text))
        expect(compiled.snapshots.length).toBe(decoded.length)

        const decodedByProvider = new Map(decoded.map((s) => [String(s.info.id), s]))
        for (const key of fullPool) {
          if (mutatedProviders.has(key)) continue
          const expected = referenceByProvider.get(key)
          expect(decodedByProvider.get(key)).toEqual(expected)
        }
      }),
  )
})