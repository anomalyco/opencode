import { MistralChat } from "../protocols/mistral-chat.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/mistral.json" with { type: "json" }

export type NativeOptions = MistralChat.NativeOptionsInput

export const mistral = Provider.make({
  id: "mistral",
  baseURL: MistralChat.DEFAULT_BASE_URL,
  auth: Provider.apiKey("MISTRAL_API_KEY"),
  catalog,
  apis: { language: MistralChat.api.with<NativeOptions>({}) },
})

export type Settings = Provider.SettingsOf<typeof mistral>

export const model = Provider.entrypoint(mistral)

export * as Mistral from "./mistral.js"
