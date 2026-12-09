import { Provider } from "../../provider.js"
import { cohere } from "../cohere.js"

export type Settings = Provider.SettingsOf<typeof cohere, "chat-completions">

export const model = Provider.entrypoint(cohere, { api: "chat-completions" })
