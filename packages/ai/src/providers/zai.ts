import { ZAIChat } from "../protocols/zai-chat.js"
import { ZAIImages } from "../protocols/zai-images.js"
import { Provider } from "../provider.js"

export type ChatOptionsInput = ZAIChat.OptionsInput

export type { ZAIImageOptions } from "../protocols/zai-images.js"

export const zai = Provider.make({
  id: "zai",
  baseURL: "https://api.z.ai/api/paas/v4",
  auth: Provider.apiKey("ZAI_API_KEY"),
  apis: {
    language: ZAIChat.api.with<ChatOptionsInput>({ compatibility: ZAIChat.compatibility }),
    image: ZAIImages.api,
  },
})

export type Settings = Provider.SettingsOf<typeof zai>

export const model = Provider.entrypoint(zai)

export * as ZAI from "./zai.js"
