import { Provider } from "../../provider.js"
import { openaiCompatible } from "../openai-compatible.js"
export type Settings = Provider.SettingsOf<typeof openaiCompatible, "system-one">
export const model = Provider.entrypoint(openaiCompatible, { api: "system-one" })
