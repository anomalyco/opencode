import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import { OpenAIImages } from "../protocols/openai-images.js"
import { Provider } from "../provider.js"
import { Endpoint } from "../route/endpoint.js"
import catalog from "./catalog/deepinfra.json" with { type: "json" }
import type { OpenAINativeOptionsInput } from "./openai-options.js"

/** DeepInfra serves the OpenAI API under `/openai`, which a custom `baseURL` gets when it lacks it. */
export const deepinfra = ({ baseURL, ...settings }: Provider.Settings<OpenAINativeOptionsInput> = {}) => {
  const root = baseURL === undefined ? undefined : Endpoint.trimBaseUrl(baseURL)
  return Provider.make({
    id: "deepinfra",
    baseURL:
      root === undefined ? "https://api.deepinfra.com/v1/openai" : root.endsWith("/openai") ? root : `${root}/openai`,
    auth: Provider.apiKey("DEEPINFRA_API_KEY"),
    catalog,
    apis: {
      language: OpenAIChat.api.with<OpenAINativeOptionsInput>({
        compatibility: { maxTokensField: "max_tokens", reasoningField: "reasoning_content" },
        capabilities: { cache: { affinity: true } },
      }),
      embedding: OpenAIEmbeddings.api,
      // DeepInfra's edits take each input image in an `image` field; `image[]` fails as missing.
      image: OpenAIImages.variant({ imageField: "image" }),
    },
  })(settings)
}

export type Settings = Provider.SettingsOf<typeof deepinfra>

export const model = Provider.entrypoint(deepinfra)

export * as DeepInfra from "./deepinfra.js"
