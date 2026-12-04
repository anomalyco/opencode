import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import { Provider } from "../provider.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

export const fireworks = Provider.make({
  id: "fireworks",
  baseURL: "https://api.fireworks.ai/inference/v1",
  auth: Provider.apiKey("FIREWORKS_API_KEY"),
  apis: {
    language: OpenAIChat.api.with<OpenAIProviderOptionsInput>({ capabilities: { cache: { affinity: true } } }),
    embedding: OpenAIEmbeddings.api,
  },
})

export type Settings = Provider.SettingsOf<typeof fireworks>

export const model = Provider.entrypoint(fireworks)

export * as Fireworks from "./fireworks.js"
