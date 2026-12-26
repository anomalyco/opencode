import { Provider } from "../../provider.js"
import { openaiCompatible } from "../openai-compatible.js"
export type Settings = Provider.SettingsOf<typeof openaiCompatible, "responses">
export const model = Provider.entrypoint(openaiCompatible, { api: "responses" })
