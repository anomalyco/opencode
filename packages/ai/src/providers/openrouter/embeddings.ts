import { Provider } from "../../provider.js"
import { openrouter } from "../openrouter.js"

export type { Settings } from "../openrouter.js"

export const model = Provider.entrypoint(openrouter, { api: "openai-embeddings" })
