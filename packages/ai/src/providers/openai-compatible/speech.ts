import { Provider } from "../../provider.js"
import { openaiCompatible } from "../openai-compatible.js"

export type Settings = Provider.SettingsOf<typeof openaiCompatible, "openai-speech">

export const model = Provider.entrypoint(openaiCompatible, { api: "openai-speech" })

export { namesProvider } from "../openai-compatible.js"
