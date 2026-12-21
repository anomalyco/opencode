import { Provider } from "../../provider.js"
import { zai } from "../zai.js"
export type Settings = Provider.SettingsOf<typeof zai, "zai-images">
export const model = Provider.entrypoint(zai, { api: "zai-images" })
