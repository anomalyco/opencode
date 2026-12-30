import { OpenResponses } from "../protocols/open-responses.js"
import { ZAIChat } from "../protocols/zai-chat.js"
import { ZAIMessages } from "../protocols/zai-messages.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/zai-coding-plan.json" with { type: "json" }

export type ChatOptionsInput = ZAIChat.OptionsInput
export type MessagesOptionsInput = ZAIMessages.OptionsInput
export type ResponsesOptionsInput = { readonly reasoningEffort?: ZAIChat.ReasoningEffort }

export const zaiCodingPlan = Provider.make({
  id: "zai-coding-plan",
  metadataKey: "zai",
  auth: Provider.apiKey("ZAI_API_KEY"),
  catalog,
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

export type Settings = Provider.SettingsOf<typeof zaiCodingPlan>

export const model = Provider.entrypoint(zaiCodingPlan)

export * as ZAICodingPlan from "./zai-coding-plan.js"
