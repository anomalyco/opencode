import { OpenAIChat } from "../protocols/openai-chat.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

export type Settings = ProviderPackage.Settings &
  OpenAIProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

export const cerebras = Provider.make({
  id: "cerebras",
  baseURL: "https://api.cerebras.ai/v1",
  auth: Provider.apiKey("CEREBRAS_API_KEY"),
  apis: {
    language: OpenAIChat.api.with<OpenAIProviderOptionsInput>({
      compatibility: { maxTokensField: "max_tokens", reasoningField: "reasoning" },
      capabilities: { cache: { affinity: true } },
    }),
  },
})

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> = Provider.entrypoint(cerebras)

export * as Cerebras from "./cerebras.js"
