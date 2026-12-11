import { Provider } from "../../provider.js"
import { vercelAIGateway } from "../vercel-ai-gateway.js"
export type Settings = Provider.SettingsOf<typeof vercelAIGateway, "openai-embeddings">
export const model = Provider.entrypoint(vercelAIGateway, { api: "openai-embeddings" })
