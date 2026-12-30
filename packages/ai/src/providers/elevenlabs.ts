import { DEFAULT_BASE_URL, ElevenLabsSpeech } from "../protocols/elevenlabs-speech.js"
import { ElevenLabsTranscription } from "../protocols/elevenlabs-transcription.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/elevenlabs.json" with { type: "json" }

export type { ElevenLabsOutputFormat, ElevenLabsSpeechOptions } from "../protocols/elevenlabs-speech.js"
export type { ElevenLabsTranscriptionOptions } from "../protocols/elevenlabs-transcription.js"

export const elevenlabs = Provider.make({
  id: "elevenlabs",
  baseURL: DEFAULT_BASE_URL,
  auth: Provider.apiKey("ELEVENLABS_API_KEY", { header: "xi-api-key" }),
  catalog,
  apis: { speech: ElevenLabsSpeech.api, transcription: ElevenLabsTranscription.api },
})

export type Settings = Provider.SettingsOf<typeof elevenlabs>

export * as ElevenLabs from "./elevenlabs.js"
