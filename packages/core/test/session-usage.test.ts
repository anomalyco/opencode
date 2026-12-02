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

test("keeps a reported zero cost, as for a request a subscription covered", () => {
  const recorded = SessionUsage.record(new Usage({ nonCachedInputTokens: 1_000_000, cost: 0 }), costs)
  expect(recorded).toEqual({
    tokens: { input: 1_000_000, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    cost: Money.USD.zero,
  })
  expect(recorded).not.toHaveProperty("contextTokens")
})

test("keeps billed token breakdown separate from contextTokens and avoids tripping long-context tiers on fallback", () => {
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

  // Two 120k fallback iterations sum to 240k billed input, while the answering attempt's context is 120k.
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
    input: 40_000,
    output: 1_000,
    reasoning: 0,
    cache: { read: 200_000, write: 0 },
  })
  expect(fallback.contextTokens).toBe(120_000)
  // Billed at standard tier: (40k * 3 + 1k * 15 + 200k * 0.3) / 1M = 0.195
  expect(fallback.cost).toBeCloseTo(0.195, 10)

  // Without contextTokens, the same 240k input selects the >200k context tier: (40k * 6 + 1k * 22.5 + 200k * 0.6) / 1M = 0.3825
  const longContext = SessionUsage.record(
    new Usage({
      nonCachedInputTokens: 40_000,
      cacheReadInputTokens: 200_000,
      outputTokens: 1_000,
    }),
    tiered,
  )
  expect(longContext).not.toHaveProperty("contextTokens")
  expect(longContext.cost).toBeCloseTo(0.3825, 10)

  // Combining billed totals does not carry or sum a single-step contextTokens count.
  const combined = SessionUsage.add(fallback, longContext)
  expect(combined).not.toHaveProperty("contextTokens")
  expect(combined.tokens.input).toBe(80_000)
  expect(combined.tokens.cache.read).toBe(400_000)
})
