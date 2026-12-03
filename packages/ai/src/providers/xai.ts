import { OpenAIChat } from "../protocols/openai-chat.js"
import { XAIImages } from "../protocols/xai-images.js"
import { XAIResponses } from "../protocols/xai-responses.js"
import { XAIVideo } from "../protocols/xai-video.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import type { LLMRequest } from "../schema/index.js"
import { statelessResponses } from "./open-responses-options.js"
import type { OpenAIOptionsInput } from "./openai-options.js"

export type XAIProviderOptionsInput = OpenAIOptionsInput &
  XAIResponses.OptionsInput & { readonly contextManagement?: never }

export type Settings = ProviderPackage.Settings &
  XAIProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

export type { XAIImageOptions } from "../protocols/xai-images.js"
export type { XAIVideoOptions } from "../protocols/xai-video.js"

export const xai = Provider.make({
  id: "xai",
  baseURL: "https://api.x.ai/v1",
  auth: Provider.apiKey("XAI_API_KEY"),
  apis: {
    language: [
      XAIResponses.api.with<XAIProviderOptionsInput>({ options: statelessResponses }),
      {
        ...OpenAIChat.api,
        headers: ({ request }: { readonly request: LLMRequest }): Record<string, string> =>
          request.affinity ? { "x-grok-conv-id": request.affinity } : {},
      }.with<XAIProviderOptionsInput>({}),
    ],
    image: XAIImages.api,
    video: XAIVideo.api,
  },
})

export const model: ProviderPackage.Model<Settings, XAIProviderOptionsInput, typeof XAIResponses.api.compact> =
  Provider.entrypoint(xai)

export * as XAI from "./xai.js"
