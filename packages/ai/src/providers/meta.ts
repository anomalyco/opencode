import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { MetaImages } from "../protocols/meta-images.js"
import { MetaMessages } from "../protocols/meta-messages.js"
import { MetaResponses } from "../protocols/meta-responses.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { ToolDefinition, type OpenString } from "../schema/index.js"
import { statelessResponses, type OpenResponsesProviderOptionsInput } from "./open-responses-options.js"

export type ProviderOptionsInput = OpenResponsesProviderOptionsInput &
  Pick<AnthropicMessages.OptionsInput, "thinking" | "effort">
export type MessagesOptionsInput = Pick<
  AnthropicMessages.OptionsInput,
  "thinking" | "effort" | "outputConfig" | "output_config" | "serviceTier" | "service_tier" | "metadata"
> & { readonly [key: string]: unknown }
export type ImageOptions = MetaImages.ImageOptions

export interface WebSearchOptions {
  readonly searchContextSize?: "low" | "medium" | "high" | (string & {})
  readonly userLocation?: {
    readonly city?: string
    readonly region?: string
    readonly country?: string
    readonly timezone?: string
  }
}

export const webSearch = (options: WebSearchOptions = {}) =>
  ToolDefinition.make({
    name: "web_search",
    description: "Search the web with Meta's hosted search tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      meta: {
        type: "web_search",
        search_context_size: options.searchContextSize,
        user_location:
          options.userLocation === undefined ? undefined : { type: "approximate", ...options.userLocation },
      },
    },
  })

export interface ImageGenerationOptions {
  readonly size?: string
  readonly outputFormat?: OpenString<"webp" | "png" | "jpeg">
  readonly reasoningStrength?: OpenString<"low" | "high">
  readonly enableImageSearch?: boolean
  readonly enableWebSearch?: boolean
  readonly enableShell?: boolean
}

export const imageGeneration = (options: ImageGenerationOptions = {}) =>
  ToolDefinition.make({
    name: "image_generation",
    description: "Generate or edit an image with Muse Image.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      meta: {
        type: "image_generation",
        size: options.size,
        output_format: options.outputFormat,
        reasoning_strength: options.reasoningStrength,
        enable_image_search: options.enableImageSearch,
        enable_web_search: options.enableWebSearch,
        enable_shell: options.enableShell,
      },
    },
  })

export type Settings = ProviderPackage.Settings &
  ProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

export const meta = Provider.make({
  id: "meta",
  baseURL: "https://api.meta.ai/v1",
  auth: Provider.apiKey("META_API_KEY"),
  apis: {
    language: [
      MetaResponses.api.with<OpenResponsesProviderOptionsInput>({ options: statelessResponses }),
      OpenAIChat.api.with<OpenResponsesProviderOptionsInput>({
        compatibility: { maxTokensField: "max_completion_tokens" },
        capabilities: { cache: { affinity: true } },
      }),
      MetaMessages.api.with<MessagesOptionsInput>({
        options: { providerOptions: { thinking: { type: "adaptive", display: "omitted" } } },
      }),
    ],
    image: MetaImages.api,
  },
})

export const model: ProviderPackage.Model<Settings, OpenResponsesProviderOptionsInput> = Provider.entrypoint(meta)

export * as Meta from "./meta.js"
