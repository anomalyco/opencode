import { Provider } from "../../provider.js"
import { meta } from "../meta.js"
export type Settings = Provider.SettingsOf<typeof meta, "responses">
export const model = Provider.entrypoint(meta, { api: "responses" })
