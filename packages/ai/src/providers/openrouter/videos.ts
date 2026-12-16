import { Provider } from "../../provider.js"
import { openrouter } from "../openrouter.js"
export type Settings = Provider.SettingsOf<typeof openrouter, "openrouter-video">
export const model = Provider.entrypoint(openrouter, { api: "openrouter-video" })
