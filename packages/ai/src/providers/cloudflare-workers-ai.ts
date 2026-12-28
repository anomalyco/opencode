import { CloudflareRunDecisions } from "../protocols/cloudflare-run-decisions.js"
import { CloudflareWorkersAIImages } from "../protocols/cloudflare-workers-ai-images.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/cloudflare-workers-ai.json" with { type: "json" }
import type { OpenAINativeOptionsInput } from "./openai-options.js"
import { CloudflareShared } from "./cloudflare-shared.js"

const ID = "cloudflare-workers-ai"

type AtLeastOne<T> = { [K in keyof T]: Required<Pick<T, K>> & Partial<Omit<T, K>> }[keyof T]

export type { CloudflareWorkersAIImageOptions } from "../protocols/cloudflare-workers-ai-images.js"

const auth = Provider.apiKey(CloudflareShared.workersAIAuthEnvVars)

/**
 * Workers AI on `accountId`: chat on the OpenAI-compatible `/ai/v1`, images and decisions on the Run API. `gatewayId`
 * is a connection setting shared with Cloudflare AI Gateway; Workers AI doesn't use it, and it never reaches a request.
 */
export const cloudflareWorkersAI = ({
  accountId,
  baseURL,
  gatewayId: _,
  ...settings
}: Provider.Settings<OpenAINativeOptionsInput> &
  AtLeastOne<{ readonly accountId: string; readonly baseURL: string }> & { readonly gatewayId?: string }) => {
  const location = { accountId, baseURL }
  const run = CloudflareShared.runBaseURL(location, ID, "CloudflareWorkersAI")
  return Provider.make({
    id: ID,
    baseURL: CloudflareShared.baseURL(location, ID, "CloudflareWorkersAI"),
    auth,
    catalog,
    apis: {
      language: OpenAIChat.api.with<OpenAINativeOptionsInput>({
        compatibility: CloudflareShared.workersAICompatibility,
      }),
      image: CloudflareWorkersAIImages.api.with({ baseURL: run }),
      decision: CloudflareRunDecisions.api.with({ baseURL: run }),
    },
  })(settings)
}

export type Settings = Provider.SettingsOf<typeof cloudflareWorkersAI>

export const model = Provider.entrypoint(cloudflareWorkersAI)

export * as CloudflareWorkersAI from "./cloudflare-workers-ai.js"
