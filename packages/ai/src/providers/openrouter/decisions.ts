import { Provider } from "../../provider.js"
import { openrouter } from "../openrouter.js"
export type Settings = Provider.SettingsOf<typeof openrouter, "system-one">
export const model = Provider.entrypoint(openrouter, { api: "system-one" })
