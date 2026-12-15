import { Provider } from "../../provider.js"
import { xai } from "../xai.js"
export type Settings = Provider.SettingsOf<typeof xai, "xai-speech">
export const model = Provider.entrypoint(xai, { api: "xai-speech" })
