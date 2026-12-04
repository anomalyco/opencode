import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import { OpenAIImages } from "../protocols/openai-images.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { SystemOne } from "../protocols/system-one.js"
import { cacheControl } from "../protocols/utils/cache.js"
import { Provider } from "../provider.js"
import { Protocol } from "../route/protocol.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"
import { statelessResponses, type OpenResponsesProviderOptionsInput } from "./open-responses-options.js"

const protocol = Protocol.make({
  id: "digitalocean-chat",
  body: {
    schema: OpenAIChat.protocol.body.schema,
    from: (request) => OpenAIChat.fromRequest(request, { cacheControl: cacheControl() }),
  },
  stream: OpenAIChat.protocol.stream,
})

export const digitalocean = Provider.make({
  id: "digitalocean",
  baseURL: "https://inference.do-ai.run/v1",
  auth: Provider.apiKey(["DIGITALOCEAN_ACCESS_TOKEN", "DIGITALOCEAN_API_KEY", "DO_INFERENCE_API_KEY"]),
  apis: {
    language: [
      { ...OpenAIChat.api, protocol }.with<OpenAIProviderOptionsInput>({
        capabilities: { cache: { affinity: true } },
        cachePolicy: "auto",
      }),
      OpenResponses.api.with<OpenResponsesProviderOptionsInput>({ options: statelessResponses }),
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
