import { Provider } from "../../provider.js"
import { elevenlabs } from "../elevenlabs.js"
export type Settings = Provider.SettingsOf<typeof elevenlabs, "elevenlabs-transcription">
export const model = Provider.entrypoint(elevenlabs, { api: "elevenlabs-transcription" })
