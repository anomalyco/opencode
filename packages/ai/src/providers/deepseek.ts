import type { ProviderPackage } from "../provider-package.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import type { ProviderAuthOption } from "../route/auth-options.js"
import { Route } from "../route/client.js"
import { Endpoint } from "../route/endpoint.js"
import { ProviderID, type ModelID, type RequestOptions } from "../schema/index.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"
import { bearerRouteDefaults, toConfig } from "./settings.js"

export const id = ProviderID.make("deepseek")
const baseURL = "https://api.deepseek.com/v1"

export type Config = Omit<RequestOptions, "providerOptions"> &
  ProviderAuthOption<"optional"> & {
    readonly baseURL?: string
    readonly providerOptions?: OpenAIProviderOptionsInput
  }

export type Settings = ProviderPackage.Settings &
  OpenAIProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

export const route = Route.make({
  id: "deepseek-chat",
  provider: id,
  providerMetadataKey: "deepseek",
  protocol: OpenAIChat.protocol,
  endpoint: Endpoint.path("/chat/completions", { baseURL }),
  framing: OpenAIChat.framing,
})

export const routes = [route]

/** DeepSeek's API takes `max_tokens` and needs `reasoning_content` on every assistant turn, even when empty. */
export const compatibility = { maxTokensField: "max_tokens", requireReasoning: true } as const

/** Whether a generic Chat Completions endpoint is DeepSeek's own API, by provider id or URL. */
export const hosts = (provider: string, baseURL: string) =>
  provider.toLowerCase() === id || baseURL.toLowerCase().includes("deepseek.com")

export const configure = (input: Config = {}) => {
  const configured = route.with(bearerRouteDefaults(input, "DEEPSEEK_API_KEY", baseURL))
  return {
    id,
    model: (modelID: string | ModelID) =>
      configured.model<OpenAIProviderOptionsInput>({ id: modelID, compatibility }),
    configure,
  }
}

export const provider = configure()

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> = (modelID, settings) =>
  configure(toConfig(settings)).model(modelID)

export * as DeepSeek from "./deepseek.js"
