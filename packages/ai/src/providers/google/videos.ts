import { Provider } from "../../provider.js"
import { google } from "../google.js"
export type Settings = Provider.SettingsOf<typeof google, "google-interactions-video">
export const model = Provider.entrypoint(google, { api: "google-interactions-video" })
