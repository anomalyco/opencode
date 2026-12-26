export const MODEL_AUTHOR_RULES = [
  { match: "beam", author: "reflection" },
  { match: "claude", author: "anthropic" },
  { match: "gemini", author: "google" },
  { match: "deepseek", author: "deepseek" },
  { match: "flint", author: "recursive" },
  { match: "glm", author: "zhipu" },
  { match: "gpt", author: "openai" },
  { match: "grok", author: "xai" },
  { match: "hy3", author: "tencent" },
  { match: "hy4", author: "tencent" },
  { match: "inkling", author: "thinkingmachines" },
  { match: "kimi", author: "moonshot" },
  { match: "longcat", author: "meituan" },
  { match: "mimo", author: "xiaomi" },
  { match: "minimax", author: "minimax" },
  { match: "muse", author: "meta" },
  { match: "nemotron", author: "nvidia" },
  { match: "qwen", author: "qwen" },
  { match: "step-5", author: "stepfun" },
] as const
export const EXCLUDED_MODELS = new Set(["alpha-gpt-next"])
export const STEALTH_MODELS = new Set([
  "crux-alpha",
  "exo",
  "frantic-ferret",
  "iceman",
  "iceman-contributor",
  "omen-alpha",
  "pulse-alpha",
  "seaglass-alpha",
  "tidepool-alpha",
  "tinsel-alpha",
  "union-alpha",
])
export const FREE_MODELS = new Set(["gpt-5-nano", "grok-code", "big-pickle"])
export const MODEL_NAME_MAX_LENGTH = 256
export const MODEL_NAME_ALIASES: Record<string, string> = {
  beam: "beam-1.0-501b-a23b",
  "beam-contributor": "beam-1.0-501b-a23b",
  "cat-jam": "beam-1.0-501b-a23b",
  "crouton-alpha": "muse-ember-1.0",
  "deepseek-flash": "deepseek-v4.1-flash",
  "deepseek-v4-1-flash-opencode-bo44an": "deepseek-v4.1-flash",
  "deepseek-v4-flash-0731": "deepseek-v4-flash",
  "deepseek-v4-flash-dsv4-flash-final-rnaovd": "deepseek-v4-flash",
  "ll-alpha": "flint-40b",
  hungerg: "step-5",
  "opencode-go/hungerg": "step-5",
  "opencode/hungerg": "step-5",
  "opencode-go/crux-alpha": "crux-alpha",
  "opencode/crux-alpha": "crux-alpha",
  "opencode-go/hy4-flash": "hy4-flash",
  "opencode/hy4-flash": "hy4-flash",
  "opencode/tinsel-alpha": "tinsel-alpha",
  "opencode-go/union-alpha": "union-alpha",
  "opencode/union-alpha": "union-alpha",
  "ox-alpha": "glm-5.3-flash",
  "x-preview-f": "glm-5.3-flash",
  "space-bunny": "minimax-m3.1-flash",
  "xiaomi/mimo-v2.5": "mimo-v2.5",
}
export const RETIRED_STAT_MODELS = ["big-pickle", ...Object.keys(MODEL_NAME_ALIASES)]
export const RETIRED_STAT_PROVIDERS = ["opencode"]
export const HY4_FLASH_SPLIT = {
  at: "2026-12-24T03:00:00Z",
  from: "hy4-flash",
  to: "hy4.1-flash",
} as const
const hy4FlashSplitAt = Date.parse(HY4_FLASH_SPLIT.at)

export function normalizeInferenceModel(value: string | undefined) {
  return (value || "unknown").toLowerCase().replace(/(-free|:free|:global)+$/, "") || "unknown"
}

export function splitHy4FlashModel(model: string, startedAt?: string) {
  if (model !== HY4_FLASH_SPLIT.from) return model
  return Date.parse(startedAt ?? "") >= hy4FlashSplitAt ? HY4_FLASH_SPLIT.to : model
}

export function modelAuthor(value: string | undefined) {
  const model = normalizeInferenceModel(value).toLowerCase()
  if (EXCLUDED_MODELS.has(model)) return undefined

  return MODEL_AUTHOR_RULES.find((item) => model.includes(item.match))?.author ?? "unknown"
}

export function statModel(model: string | undefined, providerModel: string | undefined, startedAt?: string) {
  const normalized = normalizeInferenceModel(model)
  const resolved = normalized === "big-pickle" ? normalizeInferenceModel(providerModel?.split("/").at(-1)) : normalized
  const key = resolved.toLowerCase()
  const value = Object.hasOwn(MODEL_NAME_ALIASES, key) ? MODEL_NAME_ALIASES[key] : resolved
  if (value.length > MODEL_NAME_MAX_LENGTH) return "unknown"
  return splitHy4FlashModel(value, startedAt)
}

export function statProvider(
  model: string | undefined,
  providerModel: string | undefined,
  provider: string | undefined,
) {
  const normalized = statModel(model, providerModel)
  if (STEALTH_MODELS.has(normalized)) return "unknown"

  const modelAuthorValue = modelAuthor(normalized)
  if (!modelAuthorValue) return undefined

  const providerModelAuthor = modelAuthor(providerModel)
  if (providerModelAuthor && providerModelAuthor !== "unknown") return providerModelAuthor
  if (modelAuthorValue !== "unknown") return modelAuthorValue
  if (provider && !RETIRED_STAT_PROVIDERS.includes(provider.toLowerCase())) return provider
  return modelAuthorValue
}
