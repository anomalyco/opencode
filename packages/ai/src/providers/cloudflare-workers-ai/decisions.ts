import { Provider } from "../../provider.js"
import { cloudflareWorkersAI } from "../cloudflare-workers-ai.js"
export type Settings = Provider.SettingsOf<typeof cloudflareWorkersAI, "cloudflare-run-decisions">
export const model = Provider.entrypoint(cloudflareWorkersAI, { api: "cloudflare-run-decisions" })
