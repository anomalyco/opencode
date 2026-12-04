import { MistralChat } from "../protocols/mistral-chat.js"
import { Provider } from "../provider.js"

export type ProviderOptions = MistralChat.ProviderOptionsInput

export const mistral = Provider.make({
  id: "mistral",
  baseURL: MistralChat.DEFAULT_BASE_URL,
  auth: Provider.apiKey("MISTRAL_API_KEY"),
  apis: { language: MistralChat.api.with<ProviderOptions>({}) },
})

export type Settings = Provider.SettingsOf<typeof mistral>

export const model = Provider.entrypoint(mistral)

export * as Mistral from "./mistral.js"
