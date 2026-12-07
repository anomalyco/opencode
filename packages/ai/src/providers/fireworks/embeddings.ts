import { Provider } from "../../provider.js"
import { fireworks } from "../fireworks.js"

export type { Settings } from "../fireworks.js"

export const model = Provider.entrypoint(fireworks, { api: "openai-embeddings" })
