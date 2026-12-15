import { Provider } from "../../provider.js"
import { deepinfra } from "../deepinfra.js"
export type Settings = Provider.SettingsOf<typeof deepinfra, "openai-embeddings">
export const model = Provider.entrypoint(deepinfra, { api: "openai-embeddings" })
