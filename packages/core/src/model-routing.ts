import { estimateMessageTokens } from "./session/token-estimate.js"

export interface Tier {
  readonly name: string
  readonly maxContextTokens: number
  readonly model: string
}

export interface RoutingConfig {
  readonly enabled: boolean
  readonly tiers: ReadonlyArray<Tier>
  readonly fallbackOn: ReadonlyArray<"context_overflow" | "rate_limit" | "timeout">
}

export function fromConfig(config: unknown): RoutingConfig | undefined {
  const experimental = (config as { experimental?: { model_routing?: unknown } } | undefined)?.experimental
  const raw = experimental?.model_routing
  if (!raw || typeof raw !== "object") return undefined
  const r = raw as { enabled?: boolean; tiers?: Array<{ name: string; max_context_tokens: number; model: string }>; fallback_on?: string[] }
  if (!Array.isArray(r.tiers) || r.tiers.length === 0) return undefined
  return {
    enabled: r.enabled ?? false,
    tiers: r.tiers.map((t) => ({ name: t.name, maxContextTokens: t.max_context_tokens, model: t.model })),
    fallbackOn: (r.fallback_on ?? []) as RoutingConfig["fallbackOn"],
  }
}

export function selectTier(config: RoutingConfig, estimatedTokens: number): Tier | undefined {
  if (!config.enabled) return undefined
  return config.tiers.find((t) => estimatedTokens <= t.maxContextTokens) ?? config.tiers[config.tiers.length - 1]
}

export function estimateFromMessages(messages: ReadonlyArray<{ readonly content?: string }>): number {
  return estimateMessageTokens(messages)
}
