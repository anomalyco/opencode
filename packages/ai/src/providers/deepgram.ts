import { DEFAULT_BASE_URL, DeepgramSpeech } from "../protocols/deepgram-speech.js"
import { DeepgramTranscription } from "../protocols/deepgram-transcription.js"
import { Provider } from "../provider.js"

export type { DeepgramEncoding, DeepgramSpeechOptions } from "../protocols/deepgram-speech.js"
export type { DeepgramTranscriptionOptions } from "../protocols/deepgram-transcription.js"

export const deepgram = Provider.make({
  id: "deepgram",
  baseURL: DEFAULT_BASE_URL,
  auth: Provider.apiKey("DEEPGRAM_API_KEY", { prefix: "Token " }),
  apis: { speech: DeepgramSpeech.api, transcription: DeepgramTranscription.api },
})

export type Settings = Provider.SettingsOf<typeof deepgram>

export * as Deepgram from "./deepgram.js"
