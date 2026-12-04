import { Gemini } from "../protocols/gemini.js"
import { GoogleDecisions } from "../protocols/google-decisions.js"
import {
  GoogleEmbedContent,
  type OptionsInput as GoogleEmbeddingOptionsInput,
} from "../protocols/google-embed-content.js"
import { GoogleImages } from "../protocols/google-images.js"
import { GoogleInteractions } from "../protocols/google-interactions.js"
import { GoogleInteractionsVideo } from "../protocols/google-interactions-video.js"
import { GoogleSpeech } from "../protocols/google-speech.js"
import { GoogleTranscription } from "../protocols/google-transcription.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"

export type { OptionsInput as GoogleEmbeddingOptions } from "../protocols/google-embed-content.js"
export type { GoogleImageOptions } from "../protocols/google-images.js"
export type { GoogleVideoOptions } from "../protocols/google-interactions-video.js"
export type { GoogleSpeechOptions } from "../protocols/google-speech.js"
export type { GoogleTranscriptionOptions } from "../protocols/google-transcription.js"
export type GeminiOptionsInput = Gemini.OptionsInput
export type GeminiProviderOptionsInput = Gemini.ProviderOptionsInput
export type GoogleInteractionsOptionsInput = GoogleInteractions.OptionsInput
export type GoogleDecisionsOptionsInput = GoogleDecisions.OptionsInput

export type Settings = ProviderPackage.Settings &
  Gemini.ProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

export const google = Provider.make({
  id: "google",
  baseURL: Gemini.DEFAULT_BASE_URL,
  auth: Provider.apiKey("GOOGLE_GENERATIVE_AI_API_KEY", { header: "x-goog-api-key" }),
  apis: {
    language: [
      Gemini.api.with<Gemini.ProviderOptionsInput>({}),
      GoogleInteractions.api.with<GoogleInteractions.ProviderOptionsInput>({}),
    ],
    image: GoogleImages.api,
    video: GoogleInteractionsVideo.api,
    speech: GoogleSpeech.api,
    transcription: GoogleTranscription.api,
    embedding: GoogleEmbedContent.api.with<GoogleEmbeddingOptionsInput>({}),
    decision: GoogleDecisions.api.with<GoogleDecisions.OptionsInput>({}),
  },
})

export const model: ProviderPackage.Model<Settings, Gemini.ProviderOptionsInput> = Provider.entrypoint(google)

export * as Google from "./google.js"
