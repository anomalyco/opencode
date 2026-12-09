import { Provider } from "../../provider.js"
import { openaiCompatible } from "../openai-compatible.js"

export type Settings = Provider.SettingsOf<typeof openaiCompatible, "openai-transcription">

export const model = Provider.entrypoint(openaiCompatible, { api: "openai-transcription" })

export { namesProvider } from "../openai-compatible.js"
