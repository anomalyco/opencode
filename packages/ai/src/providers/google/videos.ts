import { Provider } from "../../provider.js"
import { google } from "../google.js"

export type { Settings } from "../google.js"

export const model = Provider.entrypoint(google, { api: "google-interactions-video" })
