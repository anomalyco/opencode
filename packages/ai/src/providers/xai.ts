import { OpenAIChat } from "../protocols/openai-chat.js"
import { XAIImages } from "../protocols/xai-images.js"
import { XAIResponses } from "../protocols/xai-responses.js"
import { XAISpeech } from "../protocols/xai-speech.js"
import { XAIVideo } from "../protocols/xai-video.js"
import { Provider } from "../provider.js"
import { ToolDefinition, type LLMRequest } from "../schema/index.js"
import catalog from "./catalog/xai.json" with { type: "json" }
import { statelessResponses } from "./open-responses-options.js"
import type { OpenAIOptionsInput } from "./openai-options.js"

export type XAINativeOptionsInput = OpenAIOptionsInput &
  XAIResponses.OptionsInput & { readonly contextManagement?: never }

export type { XAIImageOptions } from "../protocols/xai-images.js"
export type { XAISpeechCodec, XAISpeechOptions } from "../protocols/xai-speech.js"
export type { XAIVideoOptions } from "../protocols/xai-video.js"

export interface WebSearchOptions {
  readonly allowedDomains?: ReadonlyArray<string>
  readonly excludedDomains?: ReadonlyArray<string>
  readonly enableImageSearch?: boolean
  readonly enableImageUnderstanding?: boolean
}

export const webSearch = (options: WebSearchOptions = {}) =>
  ToolDefinition.make({
    name: "web_search",
    description: "Search the web with xAI's hosted search tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      xai: {
        type: "web_search",
        allowed_domains: options.allowedDomains,
        excluded_domains: options.excludedDomains,
        enable_image_search: options.enableImageSearch,
        enable_image_understanding: options.enableImageUnderstanding,
      },
    },
  })

export interface XSearchOptions {
  readonly allowedXHandles?: ReadonlyArray<string>
  readonly excludedXHandles?: ReadonlyArray<string>
  readonly fromDate?: string
  readonly toDate?: string
  readonly enableImageUnderstanding?: boolean
  readonly enableVideoUnderstanding?: boolean
}

export const xSearch = (options: XSearchOptions = {}) =>
  ToolDefinition.make({
    name: "x_search",
    description: "Search X with xAI's hosted search tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      xai: {
        type: "x_search",
        allowed_x_handles: options.allowedXHandles,
        excluded_x_handles: options.excludedXHandles,
        from_date: options.fromDate,
        to_date: options.toDate,
        enable_image_understanding: options.enableImageUnderstanding,
        enable_video_understanding: options.enableVideoUnderstanding,
      },
    },
  })

export const codeExecution = () =>
  ToolDefinition.make({
    name: "code_interpreter",
    description: "Execute code with xAI's hosted code execution tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: { xai: { type: "code_interpreter" } },
  })

export interface FileSearchOptions {
  readonly vectorStoreIds: ReadonlyArray<string>
  readonly maxNumResults?: number
}

export const fileSearch = (options: FileSearchOptions) =>
  ToolDefinition.make({
    name: "file_search",
    description: "Search collections with xAI's hosted file search tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      xai: {
        type: "file_search",
        vector_store_ids: options.vectorStoreIds,
        max_num_results: options.maxNumResults,
      },
    },
  })

export const xai = Provider.make({
  id: "xai",
  baseURL: "https://api.x.ai/v1",
  auth: Provider.apiKey("XAI_API_KEY"),
  catalog,
  apis: {
    language: [
      XAIResponses.api.with<XAINativeOptionsInput>({ options: statelessResponses }),
      {
        ...OpenAIChat.api,
        headers: ({ request }: { readonly request: LLMRequest }): Record<string, string> =>
          request.affinity ? { "x-grok-conv-id": request.affinity } : {},
      }.with<XAINativeOptionsInput>({}),
    ],
    image: XAIImages.api,
    video: XAIVideo.api,
    speech: XAISpeech.api,
  },
})

export type Settings = Provider.SettingsOf<typeof xai>

export const model = Provider.entrypoint(xai)

export * as XAI from "./xai.js"
