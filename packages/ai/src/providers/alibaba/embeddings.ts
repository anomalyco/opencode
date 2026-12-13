import { Provider } from "../../provider.js"
import { alibaba } from "../alibaba.js"
export type Settings = Provider.SettingsOf<typeof alibaba, "openai-embeddings">
export const model = Provider.entrypoint(alibaba, { api: "openai-embeddings" })
