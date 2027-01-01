import { Provider } from "../../provider.js"
import { deepgram } from "../deepgram.js"
export type Settings = Provider.SettingsOf<typeof deepgram, "deepgram-speech">
export const model = Provider.entrypoint(deepgram, { api: "deepgram-speech" })
