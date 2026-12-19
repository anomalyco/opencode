import { Provider } from "../../provider.js"
import { meta } from "../meta.js"
export type Settings = Provider.SettingsOf<typeof meta, "messages">
export const model = Provider.entrypoint(meta, { api: "messages" })
