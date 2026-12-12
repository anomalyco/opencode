import { Provider } from "../../provider.js"
import { cloudflareWorkersAI } from "../cloudflare-workers-ai.js"
export type Settings = Provider.SettingsOf<typeof cloudflareWorkersAI, "cloudflare-workers-ai-images">
export const model = Provider.entrypoint(cloudflareWorkersAI, { api: "cloudflare-workers-ai-images" })
