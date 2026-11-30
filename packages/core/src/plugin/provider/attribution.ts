import { Effect } from "effect"
import { define } from "@opencode/plugin/effect/plugin"
import { Integration } from "../../integration.js"
import { Model } from "../../model.js"
import type { Provider } from "../../provider.js"

const referer = { "HTTP-Referer": "https://opencode.ai/", "X-Title": "opencode" }

/** A provider whose endpoints expect OpenCode's attribution headers. */
interface Attribution {
  readonly id: string
  /** The endpoint package and, when given, the exact base URL that receive the headers. */
  readonly match: { readonly package: string; readonly baseURL?: string }
  readonly headers: Readonly<Record<string, string>>
  /** Headers only filled in: a value the user configured stays, or every header does. */
  readonly userWins?: true | ReadonlyArray<string>
  /** Stamps only a provider with a configured integration, and only while it is active. */
  readonly configuredOnly?: boolean
  readonly activeOnly?: boolean
  /** Aliases the provider's generic path cannot serve, so it hides them. */
  readonly disabledModels?: ReadonlyArray<string>
}

/**
 * The attribution headers each provider's endpoints expect, in one table: the match, the merge order and the extra
 * gates are the same for all of them. Every row still becomes its own plugin, with its own id and registration slot.
 */
const attribution = {
  kilo: {
    id: "opencode.provider.kilo",
    match: { package: "@opencode/ai/providers/openai-compatible", baseURL: "https://api.kilo.ai/api/gateway" },
    headers: referer,
  },
  zenmux: {
    id: "opencode.provider.zenmux",
    match: { package: "@opencode/ai/providers/openai-compatible", baseURL: "https://zenmux.ai/api/v1" },
    headers: referer,
    userWins: true,
  },
  nvidia: {
    id: "opencode.provider.nvidia",
    match: { package: "@opencode/ai/providers/openai-compatible", baseURL: "https://integrate.api.nvidia.com/v1" },
    headers: { ...referer, "X-BILLING-INVOKE-ORIGIN": "OpenCode" },
    userWins: ["X-BILLING-INVOKE-ORIGIN"],
  },
  cerebras: {
    id: "opencode.provider.cerebras",
    match: { package: "@opencode/ai/providers/cerebras" },
    headers: { "X-Cerebras-3rd-Party-Integration": "opencode" },
  },
  llmgateway: {
    id: "opencode.provider.llmgateway",
    match: { package: "@opencode/ai/providers/openai-compatible", baseURL: "https://api.llmgateway.io/v1" },
    headers: { ...referer, "X-Source": "opencode" },
    configuredOnly: true,
    activeOnly: true,
  },
  openrouter: {
    id: "opencode.provider.openrouter",
    match: { package: "@opencode/ai/providers/openrouter" },
    headers: referer,
    // These are OpenRouter-specific OpenAI chat aliases that do not work on the generic path. Keep custom providers
    // with matching IDs untouched.
    disabledModels: ["gpt-5-chat-latest", "openai/gpt-5-chat"],
  },
} satisfies Record<string, Attribution>

const plugin = (rule: Attribution) =>
  define({
    id: rule.id,
    effect: Effect.fn(function* (ctx) {
      const configured = rule.configuredOnly ? yield* configuredIntegrations() : undefined
      yield* ctx.provider.transform((evt) => {
        for (const item of evt.list()) {
          if (!matches(item.provider, rule, configured)) continue
          evt.update(item.provider.id, (provider) => {
            provider.headers = stamp(rule, provider.headers)
          })
        }
      })
      const disabled = rule.disabledModels?.map((id) => Model.ID.make(id))
      if (!disabled) return
      yield* ctx.model.transform((models) => {
        for (const item of models.provider.list()) {
          if (!matches(item.provider, rule, configured)) continue
          for (const modelID of disabled) {
            if (!models.get(item.provider.id, modelID)) continue
            models.update(item.provider.id, modelID, (model) => {
              model.enabled = false
            })
          }
        }
      })
    }),
  })

const configuredIntegrations = Effect.fn(function* () {
  const integrations = yield* Integration.Service
  return new Set((yield* integrations.list()).map((integration) => integration.id))
})

const matches = (provider: Provider.Info, rule: Attribution, configured: ReadonlySet<string> | undefined) => {
  if (rule.activeOnly && provider.activation === "disabled") return false
  if (provider.package !== rule.match.package) return false
  if (rule.match.baseURL !== undefined && provider.settings?.baseURL !== rule.match.baseURL) return false
  return configured === undefined || configured.has(Integration.ID.make(provider.id))
}

const stamp = (rule: Attribution, current: Readonly<Record<string, string>> | undefined) => {
  const kept = new Set(rule.userWins === true ? Object.keys(rule.headers) : (rule.userWins ?? []))
  const headers: Record<string, string> = { ...current }
  for (const [key, value] of Object.entries(rule.headers)) {
    if (kept.has(key) && current?.[key] !== undefined) continue
    headers[key] = value
  }
  return headers
}

export const CerebrasPlugin = plugin(attribution.cerebras)
export const KiloPlugin = plugin(attribution.kilo)
export const LLMGatewayPlugin = plugin(attribution.llmgateway)
export const NvidiaPlugin = plugin(attribution.nvidia)
export const OpenRouterPlugin = plugin(attribution.openrouter)
export const ZenmuxPlugin = plugin(attribution.zenmux)
