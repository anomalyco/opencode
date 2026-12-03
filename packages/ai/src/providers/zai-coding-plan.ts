import { OpenResponses } from "../protocols/open-responses.js"
import { ZAIChat } from "../protocols/zai-chat.js"
import { ZAIMessages } from "../protocols/zai-messages.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"

export type ChatOptionsInput = ZAIChat.OptionsInput
export type MessagesOptionsInput = ZAIMessages.OptionsInput
export type ResponsesOptionsInput = { readonly reasoningEffort?: ZAIChat.ReasoningEffort }

export type Settings<Options = ChatOptionsInput> = ProviderPackage.Settings &
  Options & {
    readonly apiKey?: string | false
    /** Overrides the selected API's complete base URL. */
    readonly baseURL?: string
  }

export const zaiCodingPlan = Provider.make({
  id: "zai-coding-plan",
  metadataKey: "zai",
  auth: Provider.apiKey("ZAI_API_KEY"),
  apis: {
    language: [
      ZAIChat.api.with<ChatOptionsInput>({
        baseURL: "https://api.z.ai/api/coding/paas/v4",
        compatibility: ZAIChat.compatibility,
      }),
      ZAIMessages.api.with<MessagesOptionsInput>({
        baseURL: "https://api.z.ai/api/anthropic/v1",
        compatibility: { requireSignature: false },
      }),
      OpenResponses.api.with<ResponsesOptionsInput>({ baseURL: "https://api.z.ai/api/v1" }),
    ],
  },
})

export const model: ProviderPackage.Model<Settings, ChatOptionsInput> = Provider.entrypoint(zaiCodingPlan)

export * as ZAICodingPlan from "./zai-coding-plan.js"
