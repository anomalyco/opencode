import { OpenAIChat } from "../protocols/openai-chat.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

export type Settings = ProviderPackage.Settings &
  OpenAIProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

export const deepseek = Provider.make({
  id: "deepseek",
  baseURL: "https://api.deepseek.com/v1",
  auth: Provider.apiKey("DEEPSEEK_API_KEY"),
  apis: {
    language: OpenAIChat.api.with<OpenAIProviderOptionsInput>({ compatibility: { maxTokensField: "max_tokens" } }),
  },
})

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> = Provider.entrypoint(deepseek)

export * as DeepSeek from "./deepseek.js"
