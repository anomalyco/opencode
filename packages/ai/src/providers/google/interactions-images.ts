// Google Interactions image API (`/v1beta/interactions`), distinct from the default `generateContent` image API.
import { Provider } from "../../provider.js"
import { google } from "../google.js"
export type Settings = Provider.SettingsOf<typeof google, "google-interactions-images">
export const model = Provider.entrypoint(google, { api: "google-interactions-images" })