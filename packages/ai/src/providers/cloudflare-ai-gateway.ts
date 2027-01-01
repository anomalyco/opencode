import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { CloudflareRunDecisions } from "../protocols/cloudflare-run-decisions.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIResponses } from "../protocols/openai-responses.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import type { ApiKeyInput } from "../secret.js"
import { encodeJson } from "../utils/json.js"
import catalog from "./catalog/cloudflare-ai-gateway.json" with { type: "json" }
import { statelessResponses } from "./open-responses-options.js"
import type { OpenAINativeOptionsInput } from "./openai-options.js"
import { CloudflareShared } from "./cloudflare-shared.js"

const ID = "cloudflare-ai-gateway"

type AtLeastOne<T> = { [K in keyof T]: Required<Pick<T, K>> & Partial<Omit<T, K>> }[keyof T]

/**
 * Cloudflare AI Gateway on `accountId`. Chat and Run API decisions go through the gateway's REST API; Anthropic
 * Messages and OpenAI Responses go to the provider-native gateway endpoints, because the REST API rejects parts of
 * their request shapes (system prompt blocks, `minimal` reasoning effort). A custom `baseURL` stands in for the
 * REST API, so every model keeps using it.
 */
export const cloudflareAIGateway = ({
  accountId,
  baseURL,
  gatewayApiKey,
  gatewayId,
  metadata,
  cacheTtl,
  cacheKey,
  skipCache,
  collectLog,
  headers,
  ...settings
}: Provider.Settings<OpenAINativeOptionsInput> &
  AtLeastOne<{ readonly accountId: string; readonly baseURL: string }> & {
    readonly gatewayApiKey?: ApiKeyInput
    readonly gatewayId?: string
    readonly metadata?: unknown
    readonly cacheTtl?: number
    readonly cacheKey?: string
    readonly skipCache?: boolean
    readonly collectLog?: boolean
  }) => {
  const key = gatewayApiKey ?? settings.apiKey
  const gateway = gatewayId?.trim() || "default"
  const location = { accountId, baseURL }
  const passthrough = (provider: "anthropic/v1" | "openai") => {
    const account = CloudflareShared.accountId(location, ID, "CloudflareAIGateway")
    return typeof account === "string"
      ? `https://gateway.ai.cloudflare.com/v1/${encodeURIComponent(account)}/${encodeURIComponent(gateway)}/${provider}`
      : account
  }
  const native = baseURL === undefined
  const gatewayAuth = {
    auth: Provider.apiKey(CloudflareShared.gatewayAuthEnvVars, { header: "cf-aig-authorization", prefix: "Bearer " }),
  }
  const gatewayHeader = { "cf-aig-gateway-id": gateway }
  return Provider.make({
    id: ID,
    baseURL: CloudflareShared.baseURL(location, ID, "CloudflareAIGateway"),
    auth: Provider.apiKey(CloudflareShared.gatewayAuthEnvVars),
    catalog,
    apis: {
      language: [
        OpenAIChat.api.with<OpenAINativeOptionsInput>({
          options: { http: { headers: gatewayHeader } },
          compatibility: CloudflareShared.gatewayCompatibility,
        }),
        OpenAIResponses.api
          .with<OpenAINativeOptionsInput>({ options: statelessResponses })
          .with(
            native
              ? { baseURL: passthrough("openai"), ...gatewayAuth }
              : { options: { http: { headers: gatewayHeader } } },
          ),
        AnthropicMessages.api.with<AnthropicMessages.NativeOptionsInput>(
          native
            ? { baseURL: passthrough("anthropic/v1"), ...gatewayAuth }
            : { options: { http: { headers: gatewayHeader } } },
        ),
      ],
      decision: CloudflareRunDecisions.api.with({
        baseURL: CloudflareShared.runBaseURL(location, ID, "CloudflareAIGateway"),
        headers: gatewayHeader,
      }),
    },
  })({
    ...settings,
    apiKey: key,
    headers: {
      ...(metadata === undefined ? {} : { "cf-aig-metadata": encodeJson(metadata) }),
      ...(cacheTtl === undefined ? {} : { "cf-aig-cache-ttl": String(cacheTtl) }),
      ...(cacheKey === undefined ? {} : { "cf-aig-cache-key": cacheKey }),
      ...(skipCache === undefined ? {} : { "cf-aig-skip-cache": String(skipCache) }),
      ...(collectLog === undefined ? {} : { "cf-aig-collect-log": String(collectLog) }),
      ...headers,
    },
  })
}

export type Settings = Provider.SettingsOf<typeof cloudflareAIGateway>

/**
 * Gateway model IDs name the upstream: `openai/` models use Responses and `anthropic/` models Messages, under the
 * upstream's own model ID on the native endpoints; every other model uses chat.
 */
export const model: ProviderPackage.Model<
  Settings,
  OpenAINativeOptionsInput | AnthropicMessages.NativeOptionsInput
> = (modelID, settings) => {
  const provider = cloudflareAIGateway(settings)
  const native = settings.baseURL === undefined
  if (modelID.startsWith("openai/"))
    return provider.model(native ? modelID.replace(/^openai\//, "") : modelID, { api: "responses" })
  if (modelID.startsWith("anthropic/"))
    return provider.model(native ? modelID.replace(/^anthropic\//, "").replaceAll(".", "-") : modelID, {
      api: "messages",
    })
  if (modelID.startsWith("workers-ai/"))
    return provider.model(modelID.slice("workers-ai/".length), {
      api: "chat-completions",
      compatibility: CloudflareShared.workersAICompatibility,
    })
  return provider.model(modelID, { api: "chat-completions" })
}

export * as CloudflareAIGateway from "./cloudflare-ai-gateway.js"
