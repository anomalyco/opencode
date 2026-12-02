export * as SessionUsage from "./usage.js"

import { Usage } from "@opencode/ai/effect"
import { Money } from "@opencode/schema/money"
import type { TokenUsage } from "@opencode/schema/token-usage"
import type { Model } from "@opencode/schema/model"

const finite = (value: number) => (Number.isFinite(value) ? value : 0)
const safe = (value: number | undefined) => Math.max(0, finite(value ?? 0))

export const tokens = (usage: Usage | undefined): TokenUsage.Info => ({
  input: safe(usage?.nonCachedInputTokens),
  output: safe(usage && Usage.visibleOutputTokens(usage)),
  reasoning: safe(usage?.reasoningTokens),
  cache: {
    read: safe(usage?.cacheReadInputTokens),
    write: safe(usage?.cacheWriteInputTokens),
  },
})

// Catalog pricing is the fallback for endpoints that don't report what they charged (`Usage.cost`).
export function calculateCost(costs: Model.Info["cost"], usage: TokenUsage.Info, contextTokens?: number) {
  const context = contextTokens === undefined ? usage.input + usage.cache.read + usage.cache.write : safe(contextTokens)
  const tier = costs
    .filter((cost) => cost.tier?.type === "context" && context > cost.tier.size)
    .toSorted((a, b) => (b.tier?.size ?? 0) - (a.tier?.size ?? 0))[0]
  const cost = tier ?? costs.find((cost) => cost.tier === undefined)
  if (!cost) return Money.USD.zero
  return Money.USD.make(
    (usage.input * finite(cost.input) +
      (usage.output + usage.reasoning) * finite(cost.output) +
      usage.cache.read * finite(cost.cache.read) +
      usage.cache.write * finite(cost.cache.write)) /
      1_000_000,
  )
}

export type Recorded = {
  readonly tokens: TokenUsage.Info
  readonly cost: Money.USD
}

const contextSizedTokens = (
  usage: Usage | undefined,
  billed: TokenUsage.Info,
  contextTokens: number | undefined,
): TokenUsage.Info => {
  if (usage?.contextUsage !== undefined) {
    return {
      ...billed,
      input: safe(usage.contextUsage.input),
      cache: {
        read: safe(usage.contextUsage.cacheRead),
        write: safe(usage.contextUsage.cacheWrite),
      },
    }
  }
  if (contextTokens === undefined || contextTokens === billed.input + billed.cache.read + billed.cache.write) {
    return billed
  }
  const cached = billed.cache.read + billed.cache.write
  if (contextTokens >= cached) {
    return {
      ...billed,
      input: contextTokens - cached,
    }
  }
  return {
    ...billed,
    input: contextTokens,
    cache: { read: 0, write: 0 },
  }
}

export const record = (usage: Usage | undefined, costs: Model.Info["cost"]): Recorded => {
  const billed = tokens(usage)
  const contextTokens =
    usage?.contextTokens !== undefined
      ? safe(usage.contextTokens)
      : usage?.contextUsage !== undefined
        ? safe(usage.contextUsage.input) + safe(usage.contextUsage.cacheRead) + safe(usage.contextUsage.cacheWrite)
        : undefined
  return {
    tokens: contextSizedTokens(usage, billed, contextTokens),
    // What an endpoint says it charged beats the catalog, which can't see its peak pricing, subscriptions or routing.
    // A reported zero is authoritative.
    cost: usage?.cost === undefined ? calculateCost(costs, billed, contextTokens) : Money.USD.make(usage.cost),
  }
}

export const add = (a: Recorded, b: Recorded): Recorded => ({
  cost: Money.USD.make(a.cost + b.cost),
  tokens: {
    input: a.tokens.input + b.tokens.input,
    output: a.tokens.output + b.tokens.output,
    reasoning: a.tokens.reasoning + b.tokens.reasoning,
    cache: {
      read: a.tokens.cache.read + b.tokens.cache.read,
      write: a.tokens.cache.write + b.tokens.cache.write,
    },
  },
})
