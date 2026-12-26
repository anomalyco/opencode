import { Provider } from "../../provider.js"
import { vercelAIGateway } from "../vercel-ai-gateway.js"
export type Settings = Provider.SettingsOf<typeof vercelAIGateway, "chat-completions">
export const model = Provider.entrypoint(vercelAIGateway, { api: "chat-completions" })
