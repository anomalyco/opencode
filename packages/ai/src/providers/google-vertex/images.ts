import { Provider } from "../../provider.js"
import { googleVertex } from "../google-vertex.js"

export type { Settings } from "../google-vertex.js"

export const model = Provider.entrypoint(googleVertex, { api: "google-images" })
