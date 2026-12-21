import { Provider } from "../../provider.js"
import { fireworks } from "../fireworks.js"
export type Settings = Provider.SettingsOf<typeof fireworks, "openai-embeddings">
export const model = Provider.entrypoint(fireworks, { api: "openai-embeddings" })
