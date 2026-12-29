import { CohereChat } from "../protocols/cohere-chat.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import { Provider } from "../provider.js"
import type { OpenString } from "../schema/index.js"
import catalog from "./catalog/cohere.json" with { type: "json" }

const COMPATIBILITY_BASE_URL = "https://api.cohere.ai/compatibility/v1"

export type ChatOptionsInput = { readonly reasoningEffort?: OpenString<"none" | "high"> }
export type NativeOptions = CohereChat.NativeOptionsInput & ChatOptionsInput

export const cohere = Provider.make({
  id: "cohere",
  baseURL: CohereChat.DEFAULT_BASE_URL,
  auth: Provider.apiKey("COHERE_API_KEY"),
  catalog,
  apis: {
    language: [
      CohereChat.api.with<CohereChat.NativeOptionsInput>({}),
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

export type Settings = Provider.SettingsOf<typeof cohere>

export const model = Provider.entrypoint(cohere)

export * as Cohere from "./cohere.js"
