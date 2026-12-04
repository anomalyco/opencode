import { OpenAIChat } from "../protocols/openai-chat.js"
import { Provider } from "../provider.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

export const deepseek = Provider.make({
  id: "deepseek",
  baseURL: "https://api.deepseek.com/v1",
  auth: Provider.apiKey("DEEPSEEK_API_KEY"),
  apis: {
    language: OpenAIChat.api.with<OpenAIProviderOptionsInput>({ compatibility: { maxTokensField: "max_tokens" } }),
  },
})

export type Settings = Provider.SettingsOf<typeof deepseek>

export const model = Provider.entrypoint(deepseek)

export * as DeepSeek from "./deepseek.js"
