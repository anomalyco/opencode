import { Provider } from "../../provider.js"
import { meta } from "../meta.js"
export type Settings = Provider.SettingsOf<typeof meta, "meta-video">
export const model = Provider.entrypoint(meta, { api: "meta-video" })
