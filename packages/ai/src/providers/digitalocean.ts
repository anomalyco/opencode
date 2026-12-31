import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import { OpenAIImages } from "../protocols/openai-images.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { SystemOne } from "../protocols/system-one.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/digitalocean.json" with { type: "json" }
import type { OpenAINativeOptionsInput } from "./openai-options.js"
import { statelessResponses, type OpenResponsesNativeOptionsInput } from "./open-responses-options.js"

export const digitalocean = Provider.make({
  id: "digitalocean",
  baseURL: "https://inference.do-ai.run/v1",
  auth: Provider.apiKey(["DIGITALOCEAN_ACCESS_TOKEN", "DIGITALOCEAN_API_KEY", "DO_INFERENCE_API_KEY"]),
  catalog,
  apis: {
    language: [
      OpenAIChat.api.with<OpenAINativeOptionsInput>({
        capabilities: { cache: { affinity: true, explicit: true } },
      }),
      OpenResponses.api.with<OpenResponsesNativeOptionsInput>({ options: statelessResponses }),
    ],
    image: OpenAIImages.api,
    embedding: OpenAIEmbeddings.api,
    // DigitalOcean serves TypeSafe's Jev, which needs this header for images.
    decision: SystemOne.api.with({ headers: { "TypeSafe-Danger-Zone-Images": "true" } }),
  },
})

export type Settings = Provider.SettingsOf<typeof digitalocean>

export const model = Provider.entrypoint(digitalocean)

export * as DigitalOcean from "./digitalocean.js"
