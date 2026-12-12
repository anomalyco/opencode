import { Provider } from "../../provider.js"
import { zai } from "../zai.js"
export type Settings = Provider.SettingsOf<typeof zai, "chat-completions">
export const model = Provider.entrypoint(zai, { api: "chat-completions" })
