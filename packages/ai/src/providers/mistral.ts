import { MistralChat } from "../protocols/mistral-chat.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"

export type ProviderOptions = MistralChat.ProviderOptionsInput

export type Settings = ProviderPackage.Settings &
  ProviderOptions & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

export const mistral = Provider.make({
  id: "mistral",
  baseURL: MistralChat.DEFAULT_BASE_URL,
  auth: Provider.apiKey("MISTRAL_API_KEY"),
  apis: { language: MistralChat.api.with<ProviderOptions>({}) },
})

export const model: ProviderPackage.Model<Settings, ProviderOptions> = Provider.entrypoint(mistral)

export * as Mistral from "./mistral.js"
