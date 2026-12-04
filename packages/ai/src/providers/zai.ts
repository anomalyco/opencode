import { ZAIChat } from "../protocols/zai-chat.js"
import { ZAIImages } from "../protocols/zai-images.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"

export type ChatOptionsInput = ZAIChat.OptionsInput

export type Settings = ProviderPackage.Settings &
  ChatOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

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

export const model: ProviderPackage.Model<Settings, ChatOptionsInput> = Provider.entrypoint(zai)

export * as ZAI from "./zai.js"
