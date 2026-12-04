import { OpenAICompatibleChat } from "../protocols/openai-compatible-chat.js"
import { OpenAIEmbeddings, type OptionsInput as OpenAIEmbeddingOptions } from "../protocols/openai-embeddings.js"
import { OpenAIImages } from "../protocols/openai-images.js"
import { SystemOne } from "../protocols/system-one.js"
import { Provider } from "../provider.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

/** A host that serves the OpenAI API at `baseURL`. */
export const openaiCompatible = ({
  provider,
  ...settings
}: Provider.Settings<OpenAIProviderOptionsInput> & {
  readonly baseURL: string
  /** The provider models report and `providerMetadata` is keyed by. */
  readonly provider?: string
}) =>
  Provider.make({
    id: provider ?? "openai-compatible",
    name: "OpenAI-compatible",
    requireBaseURL: true,
    auth: Provider.apiKey([]),
    apis: {
      language: OpenAICompatibleChat.api.with<OpenAIProviderOptionsInput>({}),
      image: OpenAIImages.api,
      embedding: OpenAIEmbeddings.api.with<OpenAIEmbeddingOptions>({}),
      // Compatible hosts follow llama.cpp's System One API, which takes inline media in root `images` (alias of `files`).
      decision: SystemOne.api.with({ compatibility: { mediaInput: "root" } }),
    },
  })(settings)

export type Settings = Provider.SettingsOf<typeof openaiCompatible>

export const model = Provider.entrypoint(openaiCompatible)

export * as OpenAICompatible from "./openai-compatible.js"
