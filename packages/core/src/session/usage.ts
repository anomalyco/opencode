export * as SessionUsage from "./usage.js"

import { Usage } from "@opencode/ai/effect"
import { NonNegativeInt } from "@opencode/schema/schema"
import { Option, Schema } from "effect"
import { Money } from "@opencode/schema/money"
import type { TokenUsage } from "@opencode/schema/token-usage"
import type { Model } from "@opencode/schema/model"

const finite = (value: number) => (Number.isFinite(value) ? value : 0)
const safe = (value: number | undefined) => Math.max(0, finite(value ?? 0))

const CacheCreation = Schema.Struct({
  ephemeral_5m_input_tokens: Schema.optional(NonNegativeInt),
  ephemeral_1h_input_tokens: Schema.optional(NonNegativeInt),
})
const Iteration = Schema.Struct({ cache_creation: Schema.optional(Schema.NullOr(CacheCreation)) })
const decodeUsage = Schema.decodeUnknownOption(
  Schema.Struct({
    ...Iteration.fields,
    iterations: Schema.optional(Schema.NullOr(Schema.Array(Iteration))),
  }),
)

function writes(usage: Usage | undefined) {
  const write = safe(usage?.cacheWriteInputTokens)
  if (!write) return { write }
  // Anthropic Messages stores each response under the route's metadata key (e.g. vertex).
  const native = Object.values(usage?.native ?? {})
  if (native.length !== 1) return { write }
  const data = Option.getOrUndefined(decodeUsage(native[0]))
  if (!data) return { write }
  // Mirror the protocol's billed iterations. A complete top-level breakdown also suffices.
  const split = (items: readonly (typeof Iteration.Type)[]) => {
    const short = items.reduce((sum, item) => sum + (item.cache_creation?.ephemeral_5m_input_tokens ?? 0), 0)
    const long = items.reduce((sum, item) => sum + (item.cache_creation?.ephemeral_1h_input_tokens ?? 0), 0)
    return short + long === write ? { "5m": short, "1h": long } : undefined
  }
  const writeByTTL = (data.iterations && split(data.iterations)) ?? split([data])
  return writeByTTL ? { write, experimental: { writeByTTL } } : { write }
}

export const tokens = (usage: Usage | undefined): TokenUsage.Info => ({
  input: safe(usage?.nonCachedInputTokens),
  output: safe(usage && Usage.visibleOutputTokens(usage)),
  reasoning: safe(usage?.reasoningTokens),
  cache: {
    read: safe(usage?.cacheReadInputTokens),
    ...writes(usage),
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
  const split = usage.cache.experimental?.writeByTTL
  const rates = cost.cache.experimental?.writeByTTL
  const writeCost =
    split && rates
      ? split["5m"] * finite(rates["5m"] ?? cost.cache.write) + split["1h"] * finite(rates["1h"] ?? cost.cache.write)
      : usage.cache.write * finite(cost.cache.write)
  return Money.USD.make(
    (usage.input * finite(cost.input) +
      (usage.output + usage.reasoning) * finite(cost.output) +
      usage.cache.read * finite(cost.cache.read) +
      writeCost) /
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
  const split = write > 0 ? billed.cache.experimental?.writeByTTL : undefined
  const short = Math.min(write, Math.round((split?.["5m"] ?? 0) * ratio))
  return {
    ...billed,
    input: Math.max(0, contextTokens - read - write),
    cache: { read, write, ...(split && { experimental: { writeByTTL: { "5m": short, "1h": write - short } } }) },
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

function combined(a: TokenUsage.Info["cache"], b: TokenUsage.Info["cache"]) {
  const left = a.experimental?.writeByTTL
  const right = b.experimental?.writeByTTL
  const read = a.read + b.read
  if (!a.write) return { ...b, read }
  if (!b.write) return { ...a, read }
  const write = a.write + b.write
  if (!left || !right) return { read, write }
  return {
    read,
    write,
    experimental: { writeByTTL: { "5m": left["5m"] + right["5m"], "1h": left["1h"] + right["1h"] } },
  }
}

export const add = (a: Recorded, b: Recorded): Recorded => ({
  cost: Money.USD.make(a.cost + b.cost),
  tokens: {
    input: a.tokens.input + b.tokens.input,
    output: a.tokens.output + b.tokens.output,
    reasoning: a.tokens.reasoning + b.tokens.reasoning,
    cache: combined(a.tokens.cache, b.tokens.cache),
  },
})
