import { Provider } from "../../provider.js"
import { cloudflareAIGateway } from "../cloudflare-ai-gateway.js"
export type Settings = Provider.SettingsOf<typeof cloudflareAIGateway, "cloudflare-run-decisions">
export const model = Provider.entrypoint(cloudflareAIGateway, { api: "cloudflare-run-decisions" })
