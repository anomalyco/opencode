import { Provider } from "../../provider.js"
import { digitalocean } from "../digitalocean.js"
export type Settings = Provider.SettingsOf<typeof digitalocean, "openai-images">
export const model = Provider.entrypoint(digitalocean, { api: "openai-images" })
