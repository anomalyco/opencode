import { Provider } from "../../provider.js"
import { volcengine } from "../volcengine.js"
export type Settings = Provider.SettingsOf<typeof volcengine, "seedance-video">
export const model = Provider.entrypoint(volcengine, { api: "seedance-video" })
