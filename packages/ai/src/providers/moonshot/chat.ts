import { Provider } from "../../provider.js"
import { moonshot } from "../moonshot.js"
export type Settings = Provider.SettingsOf<typeof moonshot, "chat-completions">
export const model = Provider.entrypoint(moonshot, { api: "chat-completions" })
