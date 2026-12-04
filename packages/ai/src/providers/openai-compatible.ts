import { OpenAICompatibleChat } from "../protocols/openai-compatible-chat.js"
import { OpenAIEmbeddings, type OptionsInput as OpenAIEmbeddingOptions } from "../protocols/openai-embeddings.js"
import { OpenAIImages } from "../protocols/openai-images.js"
import { SystemOne } from "../protocols/system-one.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

export type Settings = ProviderPackage.Settings &
  OpenAIProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL: string
    /** The provider models report and `providerMetadata` is keyed by. */
    readonly provider?: string
  }

/** A host that serves the OpenAI API at `baseURL`. */
export const openaiCompatible = ({ provider, ...settings }: Partial<Settings> = {}) =>
  Provider.make({
    id: provider ?? "openai-compatible",
    auth: Provider.apiKey([]),
    apis: {
      language: OpenAICompatibleChat.api.with<OpenAIProviderOptionsInput>({}),
      // Without a `baseURL`, media, embedding and decision models keep their protocol's own host.
      image: OpenAIImages.api.with({ baseURL: "https://api.openai.com/v1" }),
      embedding: OpenAIEmbeddings.api.with<OpenAIEmbeddingOptions>({ baseURL: "https://api.openai.com/v1" }),
      // Compatible hosts follow llama.cpp's System One API, which takes inline media in root `images` (alias of `files`).
      decision: SystemOne.api.with({ baseURL: "https://api.typesafe.ai/v1", compatibility: { mediaInput: "root" } }),
    },
  })(settings)

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> = Provider.entrypoint(openaiCompatible)

export * as OpenAICompatible from "./openai-compatible.js"
