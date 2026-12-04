import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { vercelAIGateway, type ProviderOptionsInput, type Settings } from "../vercel-ai-gateway.js"

export type { Settings } from "../vercel-ai-gateway.js"

export const model: ProviderPackage.Model<Settings, ProviderOptionsInput> = Provider.entrypoint(vercelAIGateway, {
  api: "chat-completions",
})
