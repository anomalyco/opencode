import { Provider } from "../../provider.js"
import { googleVertex } from "../google-vertex.js"
export type Settings = Provider.SettingsOf<typeof googleVertex, "generate-content">
export const model = Provider.entrypoint(googleVertex, { api: "generate-content" })
