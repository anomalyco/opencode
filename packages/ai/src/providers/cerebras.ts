import { OpenAIChat } from "../protocols/openai-chat.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/cerebras.json" with { type: "json" }
import type { OpenAINativeOptionsInput } from "./openai-options.js"

export const cerebras = Provider.make({
  id: "cerebras",
  baseURL: "https://api.cerebras.ai/v1",
  auth: Provider.apiKey("CEREBRAS_API_KEY"),
  catalog,
  apis: {
    language: OpenAIChat.api.with<OpenAINativeOptionsInput>({
      compatibility: { maxTokensField: "max_tokens", reasoningField: "reasoning" },
      capabilities: { cache: { affinity: true } },
    }),
  },
})

export type Settings = Provider.SettingsOf<typeof cerebras>

export const model = Provider.entrypoint(cerebras)

export * as Cerebras from "./cerebras.js"
