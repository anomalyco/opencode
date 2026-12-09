import { Provider } from "../../provider.js"
import { cloudflareAIGateway } from "../cloudflare-ai-gateway.js"

export type { Settings } from "../cloudflare-ai-gateway.js"

export const model = Provider.entrypoint(cloudflareAIGateway, { api: "cloudflare-run-decisions" })
