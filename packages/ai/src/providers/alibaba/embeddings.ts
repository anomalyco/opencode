import { Provider } from "../../provider.js"
import { alibaba } from "../alibaba.js"

export type { Settings } from "../alibaba.js"

export const model = Provider.entrypoint(alibaba, { api: "openai-embeddings" })
