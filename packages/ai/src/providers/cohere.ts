import { CohereChat } from "../protocols/cohere-chat.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import type { OpenString } from "../schema/index.js"

const COMPATIBILITY_BASE_URL = "https://api.cohere.ai/compatibility/v1"

export type ChatOptionsInput = { readonly reasoningEffort?: OpenString<"none" | "high"> }
export type ProviderOptions = CohereChat.ProviderOptionsInput & ChatOptionsInput
export type Settings<Options = CohereChat.ProviderOptionsInput> = ProviderPackage.Settings &
  Options & { readonly apiKey?: string | false; readonly baseURL?: string }

export const cohere = Provider.make({
  id: "cohere",
  baseURL: CohereChat.DEFAULT_BASE_URL,
  auth: Provider.apiKey("COHERE_API_KEY"),
  apis: {
    language: [
      CohereChat.api.with<CohereChat.ProviderOptionsInput>({}),
      OpenAIChat.api.with<ChatOptionsInput>({
        baseURL: COMPATIBILITY_BASE_URL,
        compatibility: { maxTokensField: "max_tokens", reasoningField: "reasoning_content" },
        capabilities: { tools: { strict: false } },
      }),
    ],
    /** Embeddings through the OpenAI-compatible API; the native `/v2/embed` API is not wired up. */
    embedding: OpenAIEmbeddings.api.with({ baseURL: COMPATIBILITY_BASE_URL }),
  },
})

export const model: ProviderPackage.Model<Settings, CohereChat.ProviderOptionsInput> = Provider.entrypoint(cohere)

export * as Cohere from "./cohere.js"
