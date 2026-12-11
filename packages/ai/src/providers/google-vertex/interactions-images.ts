// Google Vertex Interactions image API (`/v1beta1/.../interactions`), distinct from the default `generateContent` image API.
import { Provider } from "../../provider.js"
import { googleVertex } from "../google-vertex.js"
export type Settings = Provider.SettingsOf<typeof googleVertex, "google-interactions-images">
export const model = Provider.entrypoint(googleVertex, { api: "google-interactions-images" })