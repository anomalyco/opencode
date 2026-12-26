import { Provider } from "../../provider.js"
import { azure } from "../azure.js"
export type Settings = Provider.SettingsOf<typeof azure, "chat-completions">
export const model = Provider.entrypoint(azure, { api: "chat-completions" })
