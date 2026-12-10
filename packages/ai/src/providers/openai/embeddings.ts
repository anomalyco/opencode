import { Provider } from "../../provider.js"
import { openai } from "../openai.js"

export type { Settings } from "../openai.js"

export const model = Provider.entrypoint(openai, { api: "openai-embeddings" })
