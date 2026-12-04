import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { Provider } from "../provider.js"

export type AnthropicOptionsInput = AnthropicMessages.OptionsInput
export type AnthropicProviderOptionsInput = AnthropicMessages.ProviderOptionsInput
export type AnthropicThinkingInput = AnthropicMessages.ThinkingInput

/** Anthropic, authenticated by an `x-api-key` (`ANTHROPIC_API_KEY`) or a bearer `authToken`. */
export const anthropic = (
  settings: Provider.Settings<AnthropicMessages.ProviderOptionsInput> & Provider.AuthTokenSettings = {},
) =>
  Provider.make({
    id: "anthropic",
    name: "Anthropic",
    baseURL: AnthropicMessages.DEFAULT_BASE_URL,
    auth: Provider.apiKey("ANTHROPIC_API_KEY", { header: "x-api-key", authToken: true }),
    apis: { language: AnthropicMessages.api.with<AnthropicMessages.ProviderOptionsInput>({}) },
  })(settings)

export type Settings = Provider.SettingsOf<typeof anthropic>

export const model = Provider.entrypoint(anthropic)

export * as Anthropic from "./anthropic.js"
