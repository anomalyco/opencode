export * as SessionUsage from "./usage.js"

import { Usage } from "@opencode/ai/effect"
import { Money } from "@opencode/schema/money"
import type { TokenUsage } from "@opencode/schema/token-usage"
import type { Model } from "@opencode/schema/model"
import { isRecord } from "@opencode/util/record"

/** Providers report the lifetime of new cache writes, not an absolute expiry or the TTL of reads. */
export function cacheTTL(usage: Usage | undefined, key: string) {
  const raw = usage?.native?.[key]
  const creation = raw?.cache_creation
  if (isRecord(creation)) {
    if (typeof creation.ephemeral_1h_input_tokens === "number" && creation.ephemeral_1h_input_tokens > 0) return "1h"
    if (typeof creation.ephemeral_5m_input_tokens === "number" && creation.ephemeral_5m_input_tokens > 0) return "5m"
  }
  const details = raw?.input_tokens_details ?? raw?.prompt_tokens_details
  if (!isRecord(details)) return
  const writes = details.cache_write_tokens_details
  if (!isRecord(writes)) return
  // A long-lived prefix can be followed by shorter-lived conversation history.
  if (typeof writes.ttl_30m_tokens === "number" && writes.ttl_30m_tokens > 0) return "30m"
  if (typeof writes.ttl_12h_tokens === "number" && writes.ttl_12h_tokens > 0) return "12h"
}

const finite = (value: number) => (Number.isFinite(value) ? value : 0)
const safe = (value: number | undefined) => Math.max(0, finite(value ?? 0))

export const tokens = (usage: Usage | undefined): TokenUsage.Info => {
  const cacheRead = safe(usage?.cacheReadInputTokens)
  const cacheWrite = safe(usage?.cacheWriteInputTokens)
  const input =
    usage?.nonCachedInputTokens !== undefined
      ? safe(usage.nonCachedInputTokens)
      : Math.max(0, safe(usage?.inputTokens) - cacheRead - cacheWrite)
  return {
    input,
    output: safe(usage && Usage.visibleOutputTokens(usage)),
    reasoning: safe(usage?.reasoningTokens),
    cache: {
      read: cacheRead,
      write: cacheWrite,
    },
  }
}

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

const contextSizedTokens = (billed: TokenUsage.Info, contextTokens: number | undefined): TokenUsage.Info => {
  const prompt = billed.input + billed.cache.read + billed.cache.write
  if (contextTokens === undefined || contextTokens === prompt) return billed
  if (contextTokens > prompt) return { ...billed, input: billed.input + (contextTokens - prompt) }
  const ratio = contextTokens / prompt
  const read = Math.round(billed.cache.read * ratio)
  const write = Math.min(contextTokens - read, Math.round(billed.cache.write * ratio))
  return {
    ...billed,
    input: Math.max(0, contextTokens - read - write),
    cache: { read, write },
  }
}

export const record = (usage: Usage | undefined, costs: Model.Info["cost"]): Recorded => {
  const billed = tokens(usage)
  const contextTokens = usage?.contextTokens === undefined ? undefined : safe(usage.contextTokens)
  return {
    tokens: contextSizedTokens(billed, contextTokens),
    // What an endpoint says it charged beats the catalog, which can't see its peak pricing, subscriptions or routing.
    // A reported zero is authoritative.
    cost:
      usage?.cost?.source === "provider" ? Money.USD.make(usage.cost.usd) : calculateCost(costs, billed, contextTokens),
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
