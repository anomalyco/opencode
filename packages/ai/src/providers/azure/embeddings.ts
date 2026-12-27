import { Provider } from "../../provider.js"
import { azure } from "../azure.js"
export type Settings = Provider.SettingsOf<typeof azure, "openai-embeddings">
export const model = Provider.entrypoint(azure, { api: "openai-embeddings" })
