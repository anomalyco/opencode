import { Provider } from "../../provider.js"
import { assemblyai } from "../assemblyai.js"
export type Settings = Provider.SettingsOf<typeof assemblyai, "assemblyai-transcription">
export const model = Provider.entrypoint(assemblyai, { api: "assemblyai-transcription" })
