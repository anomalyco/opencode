import { Provider } from "../../provider.js"
import { digitalocean } from "../digitalocean.js"

export type { Settings } from "../digitalocean.js"

export const model = Provider.entrypoint(digitalocean, { api: "openai-embeddings" })
