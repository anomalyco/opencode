import { Provider } from "../../provider.js"
import { openai } from "../openai.js"
export type Settings = Provider.SettingsOf<typeof openai, "openai-embeddings">
export const model = Provider.entrypoint(openai, { api: "openai-embeddings" })
