import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ClaudeContextCapsPlugin } from "@opencode/core/plugin/provider/claude-context-caps"
import { OpenAIContextCapsPlugin } from "@opencode/core/plugin/provider/openai-context-caps"
import { Provider } from "@opencode/core/provider"
import { SessionCompaction } from "@opencode/core/session/compaction"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { Money } from "@opencode/schema/money"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)

const full = { context: 1_050_000, input: 922_000, output: 128_000 }

const price = Money.USDPerMillionTokens.make
const base = { input: price(2), output: price(10), cache: { read: price(0.1), write: price(0) } }
const cost = [
  base,
  { ...base, tier: { type: "context", size: 500_000 }, input: price(6) },
  { ...base, tier: { type: "context", size: 272_000 }, input: price(4) },
  { ...base, tier: { type: "context", size: 128_000 }, input: price(1) },
] satisfies Model.Info["cost"]

const setup = Effect.fn(function* (value: Credential.Value) {
  const catalog = yield* Provider.Service
  yield* catalog.transform((catalog) => {
    for (const id of [
      "gpt-5.5",
      "gpt-5.6-sol",
      "gpt-6-luna",
      "gpt-6.1-sol",
      "gpt-6.1-terra",
      "gpt-6.2-sol",
      "gpt-6.3-astra",
      "gpt-6.2-astra",
      "gpt-7",
      "gpt-7-astra",
    ])
      catalog.models.update(Provider.ID.openai, Model.ID.make(id), (model) => {
        model.limit = full
        model.cost = cost
      })
    catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-6.1-sol-fast"), (model) => {
      model.modelID = Model.ID.make("gpt-6.1-sol")
      model.cost = []
      model.limit = full
    })
    for (const [provider, id] of [
      ["openai", "gpt-4.1"],
      ["openrouter", "openai/gpt-4.1-mini"],
      ["llmgateway", "gpt-5.6-sol"],
      ["llmgateway", "gpt-6.2-sol"],
    ]) {
      catalog.models.update(Provider.ID.make(provider), Model.ID.make(id), (model) => {
        model.cost = [base]
        model.limit = full
      })
    }
    catalog.models.update(Provider.ID.make("azure"), Model.ID.make("deployment"), (model) => {
      model.family = Model.Family.make("gpt-sol")
      model.limit = full
      model.cost = [base, { ...base, tier: { type: "context", size: 300_000 }, output: price(15) }]
    })
    catalog.models.update(Provider.ID.make("azure"), Model.ID.make("gpt-6.2-sol"), (model) => {
      model.modelID = Model.ID.make("custom-deployment")
      model.limit = full
      model.cost = cost
    })
    catalog.models.update(Provider.ID.make("infer"), Model.ID.make("infer/gpt-6.2-sol:low-cost"), (model) => {
      model.limit = { context: 271_999, output: 128_000 }
      model.cost = [base]
    })
    for (const [provider, id] of [
      ["opencode", "gpt-6.2-sol"],
      ["opencode", "gpt-6.3-astra"],
      ["opencode", "gpt-7"],
      ["openrouter", "openai/gpt-5.6-sol"],
      ["openrouter", "openai/gpt-6.2-sol"],
      ["amazon-bedrock", "openai.gpt-6.1-terra"],
      ["opencode", "grok-4.6"],
    ]) {
      catalog.models.update(Provider.ID.make(provider), Model.ID.make(id), (model) => {
        model.limit = full
        model.cost = cost
      })
    }
    catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-6.2-mini"), (model) => {
      model.cost = cost
      model.limit = { context: 400_000, input: 272_000, output: 128_000 }
    })
  })
  const credentials = yield* Credential.Service
  yield* credentials.create({ integrationID: Integration.ID.make("openai"), value })
  const plugin = yield* Plugin.Service
  yield* OpenAIContextCapsPlugin.effect(yield* PluginHost.make(plugin, "test"))
})

const limit = Effect.fn(function* (id: string, provider = "openai") {
  const models = yield* Model.Service
  return (yield* models.get(Provider.ID.make(provider), Model.ID.make(id)))?.limit
})

const oauth = (methodID: string) =>
  Credential.OAuth.make({
    type: "oauth",
    methodID: Integration.MethodID.make(methodID),
    access: "chatgpt-token",
    refresh: "refresh",
    expires: Date.now() + 60_000,
  })

describe("OpenAIContextCapsPlugin", () => {
  for (const methodID of ["chatgpt-browser", "chatgpt-headless", "chatgpt-token-sharing"])
    it.effect(`caps OpenAI models under ${methodID}`, () =>
      Effect.gen(function* () {
        yield* setup(oauth(methodID))

        const legacy = { context: 400_000, input: 272_000, output: 128_000 }
        const current = { context: 628_000, input: 500_000, output: 128_000 }
        expect(yield* limit("openai/gpt-6.2-sol", "openrouter")).toEqual(current)
        expect(yield* limit("gpt-7", "opencode")).toEqual(legacy)
        expect(yield* limit("gpt-5.5")).toEqual(legacy)
        expect(yield* limit("gpt-5.6-sol")).toEqual(legacy)
        expect(yield* limit("gpt-6-luna")).toEqual(legacy)
        expect(yield* limit("gpt-6.1-sol")).toEqual(current)
        expect(yield* limit("gpt-6.1-sol-fast")).toEqual(current)
        expect(yield* limit("gpt-6.1-terra")).toEqual(current)
        expect(yield* limit("gpt-6.2-sol")).toEqual(current)
        expect(yield* limit("gpt-6.3-astra")).toEqual(legacy)
        expect(yield* limit("openai/gpt-4.1-mini", "openrouter")).toEqual(full)
        expect(yield* limit("gpt-7")).toEqual(current)
        expect(yield* limit("gpt-6.2-astra")).toEqual(legacy)
        expect(yield* limit("gpt-7-astra")).toEqual(legacy)
        expect(yield* limit("gpt-6.2-mini")).toEqual(legacy)
      }),
    )

  it.effect("applies 500k cap to GPT-6.1+ Sol and Terra across providers and respects pricing tiers otherwise", () =>
    Effect.gen(function* () {
      yield* setup(Credential.Key.make({ type: "key", key: "sk-test" }))

      const capped = { context: 400_000, input: 272_000, output: 128_000 }
      const current = { context: 628_000, input: 500_000, output: 128_000 }
      expect(yield* limit("gpt-6.3-astra")).toEqual(capped)
      expect(yield* limit("gpt-5.6-sol")).toEqual(capped)
      expect(yield* limit("gpt-4.1")).toEqual(full)
      expect(yield* limit("openai/gpt-4.1-mini", "openrouter")).toEqual(full)
      expect(yield* limit("gpt-6.2-sol")).toEqual(current)
      expect(yield* limit("gpt-6.1-terra")).toEqual(current)
      expect(yield* limit("gpt-6.1-sol")).toEqual(current)
      expect(yield* limit("gpt-6.2-sol", "opencode")).toEqual(current)
      expect(yield* limit("gpt-6.3-astra", "opencode")).toEqual(capped)
      expect(yield* limit("gpt-7", "opencode")).toEqual(capped)
      expect(yield* limit("openai/gpt-5.6-sol", "openrouter")).toEqual(capped)
      expect(yield* limit("openai/gpt-6.2-sol", "openrouter")).toEqual(current)
      expect(yield* limit("openai.gpt-6.1-terra", "amazon-bedrock")).toEqual(current)
      expect(yield* limit("gpt-5.6-sol", "llmgateway")).toEqual(full)
      expect(yield* limit("gpt-6.2-sol", "llmgateway")).toEqual(current)
      expect(yield* limit("gpt-6.2-sol", "azure")).toEqual(current)
      expect(yield* limit("infer/gpt-6.2-sol:low-cost", "infer")).toEqual({ context: 271_999, output: 128_000 })
      expect(yield* limit("deployment", "azure")).toEqual({ context: 428_000, input: 300_000, output: 128_000 })
      expect(yield* limit("grok-4.6", "opencode")).toEqual(full)
      expect(yield* limit("gpt-6.1-sol-fast")).toEqual(current)
    }),
  )

  it.effect("does not restore a removed model or clone untouched models", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const providerID = Provider.ID.make("openrouter")
      const removed = Model.ID.make("openai/gpt-6.2-sol")
      const untouched = Model.ID.make("google/gemini-4-neon")
      yield* catalog.transform((catalog) => {
        catalog.models.update(providerID, removed, (model) => {
          model.family = Model.Family.make("gpt-sol")
          model.limit = full
          model.cost = [base, { ...base, tier: { type: "context", size: 272_000 }, input: price(4) }]
        })
        catalog.models.update(providerID, untouched, (model) => {
          model.family = Model.Family.make("gemini")
          model.limit = full
        })
      })
      const registry = yield* Model.Service
      yield* registry.transform((models) => {
        models.remove(providerID, removed)
      })
      const plugin = yield* Plugin.Service
      yield* OpenAIContextCapsPlugin.effect(yield* PluginHost.make(plugin, "test"))

      expect(yield* registry.get(providerID, removed)).toBeUndefined()
      const before = yield* registry.get(providerID, untouched)
      expect(before).toBeDefined()
      yield* registry.reload()
      expect(yield* registry.get(providerID, untouched)).toBe(before)
    }),
  )
})

describe("ClaudeContextCapsPlugin", () => {
  it.effect("caps 1M Claude models from any provider and leaves smaller windows alone", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models: [string, string, string, number, number, number?][] = [
        ["anthropic", "claude-opus-5-6", "claude-opus", 1_000_000, 128_000],
        ["anthropic", "claude-opus-5-5", "claude-opus", 1_000_000, 64_000],
        ["openrouter", "anthropic/claude-sonnet-5", "claude-sonnet", 1_000_000, 64_000],
        ["anthropic", "claude-haiku-5", "claude-haiku", 200_000, 64_000],
        ["anthropic", "claude-sonnet-5", "claude-sonnet", 1_000_000, 64_000, 400_000],
        ["openrouter", "google/gemini-4-neon", "gemini", 1_000_000, 64_000],
      ]
      yield* catalog.transform((catalog) => {
        for (const [providerID, id, family, context, output, input] of models)
          catalog.models.update(Provider.ID.make(providerID), Model.ID.make(id), (model) => {
            model.family = Model.Family.make(family)
            model.limit = { context, input, output }
          })
      })
      const plugin = yield* Plugin.Service
      yield* ClaudeContextCapsPlugin.effect(yield* PluginHost.make(plugin, "test"))

      const registry = yield* Model.Service
      const limits = yield* Effect.forEach(models, ([providerID, id]) =>
        registry.get(Provider.ID.make(providerID), Model.ID.make(id)).pipe(Effect.map((model) => model?.limit)),
      )
      const opus = { context: 560_000, input: 432_000, output: 128_000 }
      const capped = { context: 496_000, input: 432_000, output: 64_000 }
      const opusLimit = limits[0]
      expect(
        opusLimit &&
          SessionModelRequest.outputLimit(
            opusLimit,
            { measured: 375_000, estimated: 0 },
            SessionModelRequest.WINDOW_HEADROOM,
          ),
      ).toBe(128_000)
      expect(opusLimit && SessionModelRequest.outputLimit(opusLimit, { measured: 375_000, estimated: 0 })).toBe(128_000)
      expect(limits).toEqual([
        opus,
        capped,
        capped,
        { context: 200_000, output: 64_000 },
        { context: 1_000_000, input: 400_000, output: 64_000 },
        { context: 1_000_000, output: 64_000 },
      ])
      expect(SessionCompaction.calculateCeiling(opus, undefined)).toBe(367_200)
      expect(SessionCompaction.calculateCeiling(capped, undefined)).toBe(367_200)
    }),
  )

  it.effect("does not restore a removed model or clone untouched models", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const providerID = Provider.ID.make("openrouter")
      const removed = Model.ID.make("anthropic/claude-sonnet-5")
      const untouched = Model.ID.make("anthropic/claude-haiku-5")
      yield* catalog.transform((catalog) => {
        catalog.models.update(providerID, removed, (model) => {
          model.family = Model.Family.make("claude-sonnet")
          model.limit = { context: 1_000_000, input: 1_000_000, output: 64_000 }
        })
        catalog.models.update(providerID, untouched, (model) => {
          model.family = Model.Family.make("claude-haiku")
          model.limit = { context: 200_000, output: 64_000 }
        })
      })
      const registry = yield* Model.Service
      yield* registry.transform((models) => {
        models.remove(providerID, removed)
      })
      const plugin = yield* Plugin.Service
      yield* ClaudeContextCapsPlugin.effect(yield* PluginHost.make(plugin, "test"))

      expect(yield* registry.get(providerID, removed)).toBeUndefined()
      const before = yield* registry.get(providerID, untouched)
      expect(before).toBeDefined()
      yield* registry.reload()
      expect(yield* registry.get(providerID, untouched)).toBe(before)
    }),
  )
})
