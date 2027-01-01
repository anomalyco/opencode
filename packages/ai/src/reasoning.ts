import { claudeVersion } from "./protocols/utils/claude-model.js"
import { ReasoningEfforts, type Capabilities, type NativeOptions, type ReasoningEffort } from "./schema/options.js"

type KnownReasoningEffort = (typeof ReasoningEfforts)[number]

type ResolvedReasoning =
  | { readonly type: "disabled" }
  | { readonly type: "enabled" }
  | { readonly type: "effort"; readonly value: ReasoningEffort }
  | { readonly type: "budget"; readonly tokens: number }

const DEFAULT_BUDGETS: Record<Exclude<KnownReasoningEffort, "none">, number> = {
  minimal: 1024,
  low: 2048,
  medium: 8192,
  high: 16384,
  xhigh: 16384,
  max: 16384,
}

/**
 * Lower a portable `reasoning` level into the target protocol's `native` options using
 * `model.capabilities.reasoning`, `protocolID`, and `modelID` (for multi-family protocols such as
 * `bedrock-converse`). Returns `undefined` when nothing should be emitted (non-reasoning models or
 * unsupported control shapes).
 */
export const lowerReasoning = (
  requested: ReasoningEffort,
  capabilities: Capabilities["reasoning"],
  protocolID: string,
  modelID: string,
): NativeOptions | undefined => {
  const resolved = resolveReasoning(requested, capabilities)
  return resolved === undefined ? undefined : toNative(resolved, protocolID, modelID)
}

const resolveReasoning = (
  requested: ReasoningEffort,
  capabilities: Capabilities["reasoning"],
): ResolvedReasoning | undefined => {
  if (capabilities?.supported === false) return undefined
  if (!isKnownReasoningEffort(requested)) return { type: "effort", value: requested }
  const toggle = capabilities?.toggle === true
  const efforts = capabilities?.effort
  if (efforts !== undefined && efforts.length > 0) {
    const available = ReasoningEfforts.filter((level) => efforts.includes(level) || (level === "none" && toggle))
    const level = available.length === 0 ? requested : clampLevel(requested, available)
    return level === "none" ? { type: "disabled" } : { type: "effort", value: level }
  }
  const budget = capabilities?.budget
  if (budget !== undefined) {
    if (requested === "none") {
      if (toggle || budget.min === 0) return { type: "disabled" }
      return { type: "budget", tokens: clampBudget(budget.min ?? DEFAULT_BUDGETS.minimal, budget) }
    }
    return { type: "budget", tokens: clampBudget(DEFAULT_BUDGETS[requested], budget) }
  }
  if (toggle) return requested === "none" ? { type: "disabled" } : { type: "enabled" }
  return requested === "none" ? { type: "disabled" } : { type: "effort", value: requested }
}

const isKnownReasoningEffort = (value: ReasoningEffort): value is KnownReasoningEffort =>
  ReasoningEfforts.some((level) => level === value)

// `available` is filtered from `ReasoningEfforts`, so it is already sorted ascending: search up first, then down.
const clampLevel = (
  requested: KnownReasoningEffort,
  available: ReadonlyArray<KnownReasoningEffort>,
): KnownReasoningEffort => {
  if (available.includes(requested)) return requested
  const index = ReasoningEfforts.indexOf(requested)
  return available.find((level) => ReasoningEfforts.indexOf(level) > index) ?? available[available.length - 1]
}

const clampBudget = (tokens: number, budget: { readonly min?: number; readonly max?: number }): number => {
  const floored = budget.min === undefined ? tokens : Math.max(budget.min, tokens)
  return budget.max === undefined ? floored : Math.min(budget.max, floored)
}

// Claude 4.6+ pairs effort with adaptive thinking; earlier Claude models (such as claude-opus-4-5) are manual-only.
// Non-Claude models reusing anthropic-messages accept adaptive thinking.
const supportsAdaptiveThinking = (modelID: string) => {
  const version = claudeVersion(modelID)
  return version === undefined || version.major > 4 || (version.major === 4 && version.minor >= 6)
}

const toNative = (resolved: ResolvedReasoning, protocolID: string, modelID: string): NativeOptions | undefined => {
  switch (protocolID) {
    case "anthropic-messages":
      if (resolved.type === "disabled") return { thinking: { type: "disabled" } }
      if (resolved.type === "enabled") return { thinking: { type: "adaptive", display: "summarized" } }
      if (resolved.type === "effort")
        return supportsAdaptiveThinking(modelID)
          ? { thinking: { type: "adaptive", display: "summarized" }, effort: resolved.value }
          : { effort: resolved.value }
      return { thinking: { type: "enabled", budgetTokens: resolved.tokens } }
    case "bedrock-converse":
      if (modelID.includes("anthropic")) return toNative(resolved, "anthropic-messages", modelID)
      if (resolved.type === "effort") return { effort: resolved.value }
      if (resolved.type === "budget") return undefined
      if (modelID.includes("amazon.nova")) return { reasoningConfig: { type: resolved.type } }
      return { effort: resolved.type === "disabled" ? "none" : "high" }
    case "meta-messages":
      // Meta's /v1/messages rejects `thinking: { type: "disabled" }` with HTTP 400.
      if (resolved.type === "disabled") return undefined
      if (resolved.type === "enabled") return { thinking: { type: "adaptive" } }
      if (resolved.type === "effort") return { effort: resolved.value }
      return { thinking: { type: "enabled", budgetTokens: resolved.tokens } }
    case "alibaba-messages":
      if (resolved.type === "disabled") return { thinking: { type: "disabled" } }
      if (resolved.type === "enabled") return { thinking: { type: "enabled" } }
      if (resolved.type === "effort") return { effort: resolved.value }
      return { thinking: { type: "enabled", budgetTokens: resolved.tokens } }
    case "zai-messages":
      if (resolved.type === "disabled") return { thinking: { type: "disabled" } }
      if (resolved.type === "enabled") return { thinking: { type: "enabled" } }
      if (resolved.type === "effort") return { effort: resolved.value }
      return undefined
    case "gemini":
      if (resolved.type === "disabled") return { thinkingConfig: { thinkingBudget: 0, includeThoughts: false } }
      if (resolved.type === "enabled") return { thinkingConfig: { thinkingBudget: -1 } }
      if (resolved.type === "effort") return { thinkingConfig: { thinkingLevel: resolved.value } }
      return { thinkingConfig: { thinkingBudget: resolved.tokens } }
    case "google-interactions":
      if (resolved.type === "disabled") return { thinkingLevel: "minimal" }
      if (resolved.type === "enabled") return { thinkingLevel: "high", thinkingSummaries: "auto" }
      if (resolved.type === "effort") return { thinkingLevel: resolved.value, thinkingSummaries: "auto" }
      return undefined
    case "openai-responses":
    case "open-responses":
    case "openrouter-responses":
    case "xai-responses":
    case "meta-responses":
    case "vercel-ai-gateway-responses":
      if (resolved.type === "disabled" || (resolved.type === "effort" && resolved.value === "none"))
        return { reasoningEffort: "none" }
      if (resolved.type === "effort")
        return {
          reasoningEffort: resolved.value,
          reasoningSummary: "auto",
          include: ["reasoning.encrypted_content"],
        }
      return undefined
    case "openrouter-chat":
      if (resolved.type === "disabled") return { reasoning: { enabled: false } }
      if (resolved.type === "enabled") return { reasoning: { enabled: true } }
      if (resolved.type === "effort") return { reasoning: { effort: resolved.value } }
      return { reasoning: { max_tokens: resolved.tokens } }
    case "venice-chat":
      if (resolved.type === "disabled") return { reasoning: { enabled: false } }
      if (resolved.type === "enabled") return { reasoning: { enabled: true } }
      if (resolved.type === "effort") return { reasoningEffort: resolved.value }
      return undefined
    case "alibaba-chat":
      if (resolved.type === "disabled") return { enableThinking: false }
      if (resolved.type === "enabled") return { enableThinking: true }
      if (resolved.type === "effort") return { reasoningEffort: resolved.value }
      return { enableThinking: true, thinkingBudget: resolved.tokens }
    case "alibaba-responses":
      if (resolved.type === "disabled") return { enableThinking: false }
      if (resolved.type === "enabled") return { enableThinking: true }
      if (resolved.type === "effort") return { reasoningEffort: resolved.value }
      return undefined
    case "zai-chat":
    case "moonshot-chat":
      if (resolved.type === "disabled") return { thinking: { type: "disabled" } }
      if (resolved.type === "enabled") return { thinking: { type: "enabled" } }
      if (resolved.type === "effort") return { reasoningEffort: resolved.value }
      return undefined
    case "minimax-chat":
      if (resolved.type === "disabled") return { thinking: { type: "disabled" } }
      if (resolved.type === "enabled") return { thinking: { type: "adaptive" } }
      if (resolved.type === "effort") return { reasoningEffort: resolved.value }
      return undefined
    case "cohere-chat":
      if (resolved.type === "disabled") return { thinking: { type: "disabled" } }
      if (resolved.type === "enabled") return { thinking: { type: "enabled" } }
      if (resolved.type === "budget") return { thinking: { type: "enabled", tokenBudget: resolved.tokens } }
      return undefined
    case "vercel-ai-gateway-chat":
    case "vercel-ai-gateway-messages":
      if (resolved.type === "disabled") return { thinking: { type: "disabled" } }
      if (resolved.type === "enabled") return { thinking: { type: "adaptive" } }
      if (resolved.type === "effort") return { reasoningEffort: resolved.value }
      return { thinking: { type: "enabled", budgetTokens: resolved.tokens } }
    default:
      if (resolved.type === "disabled") return { reasoningEffort: "none" }
      if (resolved.type === "effort") return { reasoningEffort: resolved.value }
      return undefined
  }
}
