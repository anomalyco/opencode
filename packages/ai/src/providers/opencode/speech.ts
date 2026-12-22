import { Provider } from "../../provider.js"
import { opencode } from "../opencode.js"
export type Settings = Provider.SettingsOf<typeof opencode, "openai-speech">
export const model = Provider.entrypoint(opencode, { api: "openai-speech" })
