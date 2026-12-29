import { OpenAIChat } from "../protocols/openai-chat.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/togetherai.json" with { type: "json" }
import type { OpenAINativeOptionsInput } from "./openai-options.js"

export const togetherai = Provider.make({
  id: "togetherai",
  baseURL: "https://api.together.xyz/v1",
  auth: Provider.apiKey(["TOGETHER_API_KEY", "TOGETHER_AI_API_KEY"]),
  catalog,
  apis: {
    language: OpenAIChat.api.with<OpenAINativeOptionsInput>({
      compatibility: { maxTokensField: "max_tokens" },
      capabilities: { tools: { strict: false } },
    }),
  },
})

export type Settings = Provider.SettingsOf<typeof togetherai>

export const model = Provider.entrypoint(togetherai)

export * as TogetherAI from "./togetherai.js"
