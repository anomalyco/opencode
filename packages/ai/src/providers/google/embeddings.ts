import { Provider } from "../../provider.js"
import { google } from "../google.js"
export type Settings = Provider.SettingsOf<typeof google, "google-embed-content">
export const model = Provider.entrypoint(google, { api: "google-embed-content" })
