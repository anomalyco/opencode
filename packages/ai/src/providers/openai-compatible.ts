import { Effect } from "effect"
import { OpenAICompatibleChat } from "../protocols/openai-compatible-chat.js"
import { OpenAIEmbeddings, type OptionsInput as OpenAIEmbeddingOptions } from "../protocols/openai-embeddings.js"
import { OpenAIImages } from "../protocols/openai-images.js"
import { SystemOne } from "../protocols/system-one.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { ProviderConfigurationError, ProviderID } from "../schema/index.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

export type Settings = ProviderPackage.Settings &
  OpenAIProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL: string
    /** The provider models report and `providerMetadata` is keyed by. */
    readonly provider?: string
  }

/** A host that serves the OpenAI API at `baseURL`. */
export const openaiCompatible = ({ provider, baseURL, ...settings }: Partial<Settings> = {}) => {
  const id = provider ?? "openai-compatible"
  return Provider.make({
    id,
    // Every API needs the host's URL: falling back to a default host would send this host's key elsewhere.
    baseURL:
      baseURL ||
      Effect.fail(
        new ProviderConfigurationError({
          provider: ProviderID.make(id),
          message: "OpenAI-compatible providers require a baseURL",
        }),
      ),
    auth: Provider.apiKey([]),
    apis: {
      language: OpenAICompatibleChat.api.with<OpenAIProviderOptionsInput>({}),
      image: OpenAIImages.api,
      embedding: OpenAIEmbeddings.api.with<OpenAIEmbeddingOptions>({}),
      // Compatible hosts follow llama.cpp's System One API, which takes inline media in root `images` (alias of `files`).
      decision: SystemOne.api.with({ compatibility: { mediaInput: "root" } }),
    },
  })(settings)
}

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> = Provider.entrypoint(openaiCompatible)

export * as OpenAICompatible from "./openai-compatible.js"
