import { Effect } from "effect"
import type { Api } from "../api.js"
import { Endpoint } from "../route/endpoint.js"
import { ProviderID, AIError } from "../schema/index.js"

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
  Effect.fail(
    new AIError({ reason: new AIError.ProviderConfiguration({ provider: ProviderID.make(provider), message }) }),
  )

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

/**
 * Workers AI validates assistant `content` as a string and rejects the `null` that OpenAI Chat sends on a replayed
 * tool-call-only message. The AI Gateway routes Workers AI models under a `workers-ai/` prefix.
 */
export const workersAICompatibility = { requireAssistantContent: true }

export const gatewayCompatibility = (modelID: string) =>
  modelID.startsWith("workers-ai/") ? workersAICompatibility : {}

export * as CloudflareShared from "./cloudflare-shared.js"
