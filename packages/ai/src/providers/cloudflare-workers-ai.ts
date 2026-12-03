import { CloudflareRunExtraction } from "../experimental/cloudflare-run-extraction.js"
import { CloudflareRunDecisions } from "../protocols/cloudflare-run-decisions.js"
import { CloudflareWorkersAIImages } from "../protocols/cloudflare-workers-ai-images.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { Auth } from "../route/auth.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"
import { CloudflareShared } from "./cloudflare-shared.js"

const ID = "cloudflare-workers-ai"
export const authEnvVars = ["CLOUDFLARE_API_KEY", "CLOUDFLARE_WORKERS_AI_TOKEN", "CLOUDFLARE_API_TOKEN"] as const

type WorkersAIURL = AtLeastOne<{
  readonly accountId: string
  readonly baseURL: string
}>

type AtLeastOne<T> = { [K in keyof T]: Required<Pick<T, K>> & Partial<Omit<T, K>> }[keyof T]

export type Settings = ProviderPackage.Settings &
  OpenAIProviderOptionsInput &
  WorkersAIURL & {
    readonly apiKey?: string | false
  }

export type { CloudflareWorkersAIImageOptions } from "../protocols/cloudflare-workers-ai-images.js"

const auth = Provider.apiKey(authEnvVars)

/** Workers AI on `accountId`: chat on the OpenAI-compatible `/ai/v1`, images and decisions on the Run API. */
export const cloudflareWorkersAI = ({ accountId, baseURL, ...settings }: Partial<Settings> = {}) => {
  const location = { accountId, baseURL }
  const run = CloudflareShared.runBaseURL(location, ID, "CloudflareWorkersAI")
  return Provider.make({
    id: ID,
    baseURL: CloudflareShared.baseURL(location, ID, "CloudflareWorkersAI"),
    auth,
    apis: {
      language: OpenAIChat.api.with<OpenAIProviderOptionsInput>({}),
      image: CloudflareWorkersAIImages.api.with({ baseURL: run }),
      decision: CloudflareRunDecisions.api.with({ baseURL: run }),
    },
  })(settings)
}

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> =
  Provider.entrypoint(cloudflareWorkersAI)

/** Experimental: Clairic extraction on the Run API. */
export const extractionModel = (modelID: string, { accountId, baseURL, apiKey }: Partial<Settings> = {}) =>
  CloudflareRunExtraction.model({
    id: modelID,
    auth: Auth.fromAuthentication(auth, apiKey),
    baseURL: CloudflareShared.runBaseURL({ accountId, baseURL }, ID, "CloudflareWorkersAI"),
  })

export * as CloudflareWorkersAI from "./cloudflare-workers-ai.js"
