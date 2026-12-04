import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import { Provider } from "../provider.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

/** DeepInfra serves the OpenAI API under `/openai`, which a custom `baseURL` gets when it lacks it. */
export const deepinfra = ({ baseURL, ...settings }: Provider.Settings<OpenAIProviderOptionsInput> = {}) => {
  const root = baseURL?.replace(/\/+$/, "")
  return Provider.make({
    id: "deepinfra",
    baseURL:
      root === undefined ? "https://api.deepinfra.com/v1/openai" : root.endsWith("/openai") ? root : `${root}/openai`,
    auth: Provider.apiKey("DEEPINFRA_API_KEY"),
    apis: {
      language: OpenAIChat.api.with<OpenAIProviderOptionsInput>({
        compatibility: { maxTokensField: "max_tokens", reasoningField: "reasoning_content" },
        capabilities: { cache: { affinity: true } },
      }),
      embedding: OpenAIEmbeddings.api,
    },
  })(settings)
}

export type Settings = Provider.SettingsOf<typeof deepinfra>

export const model = Provider.entrypoint(deepinfra)

export * as DeepInfra from "./deepinfra.js"
