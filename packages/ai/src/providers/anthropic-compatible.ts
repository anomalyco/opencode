import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { Provider } from "../provider.js"

export type AnthropicOptionsInput = AnthropicMessages.OptionsInput
export type AnthropicProviderOptionsInput = AnthropicMessages.ProviderOptionsInput
export type AnthropicThinkingInput = AnthropicMessages.ThinkingInput

/** A host that serves the Anthropic Messages API at `baseURL`, authenticated by an `x-api-key` or a bearer token. */
export const anthropicCompatible = ({
  provider,
  ...settings
}: Provider.Settings<AnthropicMessages.ProviderOptionsInput> &
  Provider.AuthTokenSettings & {
    readonly baseURL: string
    /** The provider models report and `providerMetadata` is keyed by. */
    readonly provider?: string
  }) =>
  Provider.make({
    id: provider ?? "anthropic-compatible",
    name: "Anthropic-compatible",
    requireBaseURL: true,
    auth: Provider.apiKey([], { header: "x-api-key", authToken: true }),
    apis: { language: AnthropicMessages.api.with<AnthropicMessages.ProviderOptionsInput>({}) },
  })(settings)

export type Settings = Provider.SettingsOf<typeof anthropicCompatible>

export const model = Provider.entrypoint(anthropicCompatible)

export * as AnthropicCompatible from "./anthropic-compatible.js"
