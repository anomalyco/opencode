import { Gemini } from "../protocols/gemini.js"
import { GoogleDecisions } from "../protocols/google-decisions.js"
import {
  GoogleEmbedContent,
  type OptionsInput as GoogleEmbeddingOptionsInput,
} from "../protocols/google-embed-content.js"
import { GoogleImages } from "../protocols/google-images.js"
import { GoogleInteractions } from "../protocols/google-interactions.js"
import { GoogleInteractionsImages } from "../protocols/google-interactions-images.js"
import { GoogleInteractionsVideo } from "../protocols/google-interactions-video.js"
import { GoogleSpeech } from "../protocols/google-speech.js"
import { GoogleTranscription } from "../protocols/google-transcription.js"
import { Provider } from "../provider.js"
import { ToolDefinition, type OpenString } from "../schema/index.js"
import catalog from "./catalog/google.json" with { type: "json" }

export type { OptionsInput as GoogleEmbeddingOptions } from "../protocols/google-embed-content.js"
export type { GoogleImageOptions } from "../protocols/google-images.js"
export type {
  GoogleInteractionsImageAnnotation,
  GoogleInteractionsImageOptions,
  GoogleInteractionsImageResponseFormat,
} from "../protocols/google-interactions-images.js"
export type { GoogleVideoOptions } from "../protocols/google-interactions-video.js"
export type { GoogleSpeechOptions } from "../protocols/google-speech.js"
export type { GoogleTranscriptionOptions } from "../protocols/google-transcription.js"
export type GeminiOptionsInput = Gemini.OptionsInput
export type GeminiNativeOptionsInput = Gemini.NativeOptionsInput
export type GoogleInteractionsOptionsInput = GoogleInteractions.OptionsInput
export type GoogleDecisionsOptionsInput = GoogleDecisions.OptionsInput

export const google = Provider.make({
  id: "google",
  baseURL: Gemini.DEFAULT_BASE_URL,
  auth: Provider.apiKey(["GOOGLE_GENERATIVE_AI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY"], {
    header: "x-goog-api-key",
  }),
  catalog,
  apis: {
    language: [
      Gemini.api.with<Gemini.NativeOptionsInput>({}),
      GoogleInteractions.api.with<GoogleInteractions.NativeOptionsInput>({}),
    ],
    image: [GoogleImages.api, GoogleInteractionsImages.api],
    video: GoogleInteractionsVideo.api,
    speech: GoogleSpeech.api,
    transcription: GoogleTranscription.api,
    embedding: GoogleEmbedContent.api.with<GoogleEmbeddingOptionsInput>({}),
    decision: GoogleDecisions.api.with<GoogleDecisions.OptionsInput>({}),
  },
})

export type Settings = Provider.SettingsOf<typeof google>

export const model = Provider.entrypoint(google)

export interface GoogleSearchOptions {
  readonly searchTypes?: ReadonlyArray<OpenString<"web_search" | "image_search" | "enterprise_web_search">>
}

export const googleSearch = (options: GoogleSearchOptions = {}) =>
  ToolDefinition.make({
    name: "google_search",
    description: "Search the web with Google Search.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      google: {
        type: "google_search",
        ...(options.searchTypes === undefined ? {} : { search_types: options.searchTypes }),
      },
    },
  })

export const urlContext = () =>
  ToolDefinition.make({
    name: "url_context",
    description: "Fetch and read URL context with Google's hosted tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: { google: { type: "url_context" } },
  })

export const codeExecution = () =>
  ToolDefinition.make({
    name: "code_execution",
    description: "Execute code with Google's hosted code execution tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: { google: { type: "code_execution" } },
  })

export * as Google from "./google.js"
