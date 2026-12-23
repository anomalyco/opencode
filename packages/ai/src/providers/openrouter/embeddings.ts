import { Provider } from "../../provider.js"
import { openrouter } from "../openrouter.js"
export type Settings = Provider.SettingsOf<typeof openrouter, "openai-embeddings">
export const model = Provider.entrypoint(openrouter, { api: "openai-embeddings" })
