import { Provider } from "../../provider.js"
import { cloudflareWorkersAI } from "../cloudflare-workers-ai.js"

export type { Settings } from "../cloudflare-workers-ai.js"

export const model = Provider.entrypoint(cloudflareWorkersAI, { api: "cloudflare-workers-ai-images" })
