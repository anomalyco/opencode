import { Provider } from "../../provider.js"
import { cohere } from "../cohere.js"

export type Settings = Provider.SettingsOf<typeof cohere, "openai-embeddings">

export const model = Provider.entrypoint(cohere, { api: "openai-embeddings" })
