import { ZAIChat } from "../protocols/zai-chat.js"
import { ZAIImages } from "../protocols/zai-images.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/zai.json" with { type: "json" }

export type ChatOptionsInput = ZAIChat.OptionsInput

export type { ZAIImageOptions } from "../protocols/zai-images.js"

export const zai = Provider.make({
  id: "zai",
  baseURL: "https://api.z.ai/api/paas/v4",
  auth: Provider.apiKey("ZAI_API_KEY"),
  catalog,
  apis: {
    language: ZAIChat.api.with<ChatOptionsInput>({ compatibility: ZAIChat.compatibility }),
    image: ZAIImages.api,
  },
})

export type Settings = Provider.SettingsOf<typeof zai>

export const model = Provider.entrypoint(zai)

export * as ZAI from "./zai.js"
