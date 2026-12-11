import { OpenAICompatibleChat } from "../protocols/openai-compatible-chat.js"
import { OpenAIEmbeddings, type OptionsInput as OpenAIEmbeddingOptions } from "../protocols/openai-embeddings.js"
import { OpenAIImages } from "../protocols/openai-images.js"
import { OpenAISpeech } from "../protocols/openai-speech.js"
import { OpenAITranscription } from "../protocols/openai-transcription.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { SystemOne } from "../protocols/system-one.js"
import { Provider } from "../provider.js"
import { statelessResponses, type OpenResponsesNativeOptionsInput } from "./open-responses-options.js"
import type { OpenAINativeOptionsInput } from "./openai-options.js"

export type { OpenResponsesOptionsInput, OpenResponsesNativeOptionsInput } from "./open-responses-options.js"

/** A host that serves the OpenAI API at `baseURL`. */
export const openaiCompatible = (
  settings: Provider.Settings<OpenAINativeOptionsInput> & {
    readonly baseURL: string
    /** The provider models report and `native` is keyed by. */
    readonly provider?: string
  },
) =>
  Provider.make({
    id: "openai-compatible",
    idFromSettings: true,
    name: "OpenAI-compatible",
    requireBaseURL: true,
    auth: Provider.apiKey([]),
    apis: {
      language: [
        OpenAICompatibleChat.api.with<OpenAINativeOptionsInput>({}),
        OpenResponses.api.with<OpenResponsesNativeOptionsInput>({ options: statelessResponses }),
      ],
      image: OpenAIImages.api,
      embedding: OpenAIEmbeddings.api.with<OpenAIEmbeddingOptions>({}),
      speech: OpenAISpeech.api,
      transcription: OpenAITranscription.api,
      // Compatible hosts follow llama.cpp's System One API, which takes inline media in root `images` (alias of `files`).
      decision: SystemOne.api.with({ compatibility: { mediaInput: "root" } }),
    },
  })(settings)

export type Settings = Provider.SettingsOf<typeof openaiCompatible>

export const model = Provider.entrypoint(openaiCompatible)

export * as OpenAICompatible from "./openai-compatible.js"
