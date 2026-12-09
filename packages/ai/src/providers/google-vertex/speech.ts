import { Provider } from "../../provider.js"
import { googleVertex } from "../google-vertex.js"

export type Settings = Provider.SettingsOf<typeof googleVertex, "google-speech">

export const model = Provider.entrypoint(googleVertex, { api: "google-speech" })
