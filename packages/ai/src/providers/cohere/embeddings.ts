import { Provider } from "../../provider.js"
import { cohere, type Settings as CohereSettings } from "../cohere.js"

export type Settings = CohereSettings<Readonly<Record<string, unknown>>>

export const model = Provider.entrypoint(cohere, { api: "openai-embeddings" })
