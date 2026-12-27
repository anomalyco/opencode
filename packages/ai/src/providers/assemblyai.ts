import { AssemblyAITranscription, DEFAULT_BASE_URL } from "../protocols/assemblyai-transcription.js"
import { Provider } from "../provider.js"

export type { AssemblyAITranscriptionOptions } from "../protocols/assemblyai-transcription.js"

/** `baseURL: "https://api.eu.assemblyai.com"` for the EU region. */
export const assemblyai = Provider.make({
  id: "assemblyai",
  baseURL: DEFAULT_BASE_URL,
  // The key is the whole `authorization` value, without a scheme.
  auth: Provider.apiKey("ASSEMBLYAI_API_KEY", { prefix: "" }),
  apis: { transcription: AssemblyAITranscription.api },
})

export type Settings = Provider.SettingsOf<typeof assemblyai>

export * as AssemblyAI from "./assemblyai.js"
