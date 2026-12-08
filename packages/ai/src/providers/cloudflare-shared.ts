import { Effect } from "effect"
import type { Api } from "../api.js"
import { Endpoint } from "../route/endpoint.js"
import { ProviderConfigurationError, ProviderID } from "../schema/index.js"

type AccountURL = { readonly accountId?: string; readonly baseURL?: string }

/** Environment variables Cloudflare AI Gateway reads its token from. */
export const gatewayAuthEnvVars = ["CLOUDFLARE_API_TOKEN", "CF_AIG_TOKEN"] as const

/** Environment variables Cloudflare Workers AI reads its key from. */
export const workersAIAuthEnvVars = [
  "CLOUDFLARE_API_KEY",
  "CLOUDFLARE_WORKERS_AI_TOKEN",
  "CLOUDFLARE_API_TOKEN",
] as const

const invalid = (provider: string, message: string) =>
  Effect.fail(new ProviderConfigurationError({ provider: ProviderID.make(provider), message }))

/** The account ID, or the error a request gets without one. */
export const accountId = (input: AccountURL, provider: string, name: string) =>
  input.accountId
    ? input.accountId
    : invalid(provider, `${name}.configure requires accountId unless baseURL is supplied`)

/** The OpenAI-compatible `/ai/v1` base: `baseURL`, else the account's. */
export const baseURL = (input: AccountURL, provider: string, name: string): Api.BaseURL => {
  if (input.baseURL) return input.baseURL
  const account = accountId(input, provider, name)
  return typeof account === "string"
    ? `https://api.cloudflare.com/client/v4/accounts/${encodeURIComponent(account)}/ai/v1`
    : account
}

/** The Run API (`/ai/run`) next to the `/ai/v1` base. */
export const runBaseURL = (input: AccountURL, provider: string, name: string): Api.BaseURL => {
  const base = baseURL(input, provider, name)
  if (typeof base !== "string") return base
  const url = Endpoint.trimBaseUrl(base)
  if (!url.endsWith("/ai/v1"))
    return invalid(provider, `${name} needs accountId or a baseURL ending in /ai/v1 to derive the Run API base`)
  return `${url.slice(0, -"/v1".length)}/run`
}

// These Workers AI models reject `content: null` on a replayed assistant message that only carries tool calls.
const REQUIRE_ASSISTANT_CONTENT = new Set([
  "@cf/ibm-granite/granite-4.0-h-micro",
  "@cf/meta/llama-3.3-70b-instruct-fp8-fast",
  "@cf/openai/gpt-oss-120b",
  "@cf/openai/gpt-oss-20b",
])

/** Workers AI chat compatibility by model ID, with or without the AI Gateway's `workers-ai/` prefix. */
export const workersAICompatibility = (modelID: string) =>
  REQUIRE_ASSISTANT_CONTENT.has(modelID.replace(/^workers-ai\//, "")) ? { requireAssistantContent: true } : {}

export * as CloudflareShared from "./cloudflare-shared.js"
