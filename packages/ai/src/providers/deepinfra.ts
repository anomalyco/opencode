import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

export type Settings = ProviderPackage.Settings &
  OpenAIProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

/** DeepInfra serves the OpenAI API under `/openai`, which a custom `baseURL` gets when it lacks it. */
export const deepinfra = ({ baseURL, ...settings }: Settings = {}) => {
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

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> = Provider.entrypoint(deepinfra)

export * as DeepInfra from "./deepinfra.js"
