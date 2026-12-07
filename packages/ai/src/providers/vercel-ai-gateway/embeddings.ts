import { Provider } from "../../provider.js"
import { vercelAIGateway } from "../vercel-ai-gateway.js"

export type { Settings } from "../vercel-ai-gateway.js"

export const model = Provider.entrypoint(vercelAIGateway, { api: "openai-embeddings" })
