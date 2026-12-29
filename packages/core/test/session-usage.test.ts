import { expect, test } from "bun:test"
import { Usage } from "@opencode/ai/effect"
import { Money } from "@opencode/schema/money"
import { SessionUsage } from "@opencode/core/session/usage"

// $1 per million fresh input tokens, so a million of them price at $1 from the catalog.
const costs = [
  {
    input: Money.USDPerMillionTokens.make(1),
    output: Money.USDPerMillionTokens.make(2),
    cache: { read: Money.USDPerMillionTokens.zero, write: Money.USDPerMillionTokens.zero },
  },
]

test("prices the tokens from the catalog when the endpoint reports no cost", () => {
  expect(SessionUsage.record(new Usage({ nonCachedInputTokens: 1_000_000 }), costs).cost).toBe(Money.USD.make(1))
})

const rates = { "5m": Money.USDPerMillionTokens.make(5), "1h": Money.USDPerMillionTokens.make(8) }
const prices = [
  {
    ...costs[0]!,
    cache: { read: Money.USDPerMillionTokens.zero, write: rates["5m"], experimental: { writeByTTL: rates } },
  },
]

test("prices Anthropic cache writes by lifetime without counting the total twice", () => {
  const usage = new Usage({
    cacheWriteInputTokens: 100_000,
    native: { anthropic: { cache_creation: { ephemeral_5m_input_tokens: 50_000, ephemeral_1h_input_tokens: 50_000 } } },
  })
  const recorded = SessionUsage.record(usage, prices)
  expect(recorded.tokens.cache.write).toBe(100_000)
  expect(recorded.tokens.cache.experimental?.writeByTTL).toEqual({ "5m": 50_000, "1h": 50_000 })
  expect(recorded.cost).toBeCloseTo(0.65, 10)
})

test("sums cache creation across Anthropic-compatible iterations before scaling to context", () => {
  const usage = new Usage({
    cacheWriteInputTokens: 100_000,
    contextTokens: 50_000,
    native: {
      vertex: {
        iterations: [
          { cache_creation_input_tokens: 40_000, cache_creation: { ephemeral_5m_input_tokens: 40_000 } },
          { cache_creation_input_tokens: 60_000, cache_creation: { ephemeral_1h_input_tokens: 60_000 } },
        ],
      },
    },
  })
  const recorded = SessionUsage.record(usage, prices)
  expect(recorded.cost).toBeCloseTo(0.68, 10)
  expect(recorded.tokens.cache.experimental?.writeByTTL).toEqual({ "5m": 20_000, "1h": 30_000 })
  expect(SessionUsage.add(recorded, recorded).tokens.cache.experimental?.writeByTTL).toEqual({
    "5m": 40_000,
    "1h": 60_000,
  })
})

test("omits the cache breakdown when context scaling rounds writes to zero", () => {
  const usage = new Usage({
    nonCachedInputTokens: 99,
    cacheWriteInputTokens: 1,
    contextTokens: 1,
    native: { anthropic: { cache_creation: { ephemeral_1h_input_tokens: 1 } } },
  })
  const recorded = SessionUsage.record(usage, prices)
  expect(recorded.tokens.cache).toEqual({ read: 0, write: 0 })
  expect(recorded.cost).toBeCloseTo(0.000107, 10)
})

test("keeps a reported zero cost, as for a request a subscription covered", () => {
  const recorded = SessionUsage.record(
    new Usage({ nonCachedInputTokens: 1_000_000, cost: { usd: 0, source: "provider" } }),
    costs,
  )
  expect(recorded).toEqual({
    tokens: { input: 1_000_000, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    cost: Money.USD.zero,
  })
  expect(recorded).not.toHaveProperty("contextTokens")
})

test("records billed-accurate cost while storing context-sized tokens for fallback, compaction, and raw_prompt_token", () => {
  const tiered = [
    {
      input: Money.USDPerMillionTokens.make(3),
      output: Money.USDPerMillionTokens.make(15),
      cache: {
        read: Money.USDPerMillionTokens.make(0.3),
        write: Money.USDPerMillionTokens.make(3.75),
      },
    },
    {
      tier: { type: "context" as const, size: 200_000 },
      input: Money.USDPerMillionTokens.make(6),
      output: Money.USDPerMillionTokens.make(22.5),
      cache: {
        read: Money.USDPerMillionTokens.make(0.6),
        write: Money.USDPerMillionTokens.make(7.5),
      },
    },
  ]

  // Anthropic server-side fallback: two 120k iterations sum to 240k billed input, while contextTokens is 120k.
  // Stored tokens scale proportionally to sum to 120k while cost stays billed-accurate on the full 240k.
  const fallback = SessionUsage.record(
    new Usage({
      nonCachedInputTokens: 40_000,
      cacheReadInputTokens: 200_000,
      outputTokens: 1_000,
      contextTokens: 120_000,
    }),
    tiered,
  )
  expect(fallback.tokens).toEqual({
    input: 20_000,
    output: 1_000,
    reasoning: 0,
    cache: { read: 100_000, write: 0 },
  })
  expect(fallback).not.toHaveProperty("contextTokens")
  // Billed at standard tier on full billed tokens: (40k * 3 + 1k * 15 + 200k * 0.3) / 1M = 0.195
  expect(fallback.cost).toBeCloseTo(0.195, 10)

  // Google Interactions raw_prompt_token: contextTokens exceeds billed prompt tokens; input is adjusted while
  // preserving cache breakdown, and cost is computed from billed tokens using contextTokens for tier selection.
  const google = SessionUsage.record(
    new Usage({
      nonCachedInputTokens: 10_000,
      cacheReadInputTokens: 50_000,
      outputTokens: 1_000,
      contextTokens: 250_000,
    }),
    tiered,
  )
  expect(google.tokens).toEqual({
    input: 200_000,
    output: 1_000,
    reasoning: 0,
    cache: { read: 50_000, write: 0 },
  })
  // Billed at >200k tier because contextTokens is 250k: (10k * 6 + 1k * 22.5 + 50k * 0.6) / 1M = 0.1125
  expect(google.cost).toBeCloseTo(0.1125, 10)

  // Without contextTokens, the same 240k input selects the >200k context tier: (40k * 6 + 1k * 22.5 + 200k * 0.6) / 1M = 0.3825
  const longContext = SessionUsage.record(
    new Usage({
      nonCachedInputTokens: 40_000,
      cacheReadInputTokens: 200_000,
      outputTokens: 1_000,
    }),
    tiered,
  )
  expect(longContext.tokens).toEqual({
    input: 40_000,
    output: 1_000,
    reasoning: 0,
    cache: { read: 200_000, write: 0 },
  })
  expect(longContext.cost).toBeCloseTo(0.3825, 10)
})
