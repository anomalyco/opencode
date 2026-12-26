import { Provider } from "../../provider.js"
import { openai } from "../openai.js"
export type Settings = Provider.SettingsOf<typeof openai, "chat-completions">
export const model = Provider.entrypoint(openai, { api: "chat-completions" })
