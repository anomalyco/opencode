import { Provider } from "../../provider.js"
import { meta } from "../meta.js"
export type Settings = Provider.SettingsOf<typeof meta, "chat-completions">
export const model = Provider.entrypoint(meta, { api: "chat-completions" })
