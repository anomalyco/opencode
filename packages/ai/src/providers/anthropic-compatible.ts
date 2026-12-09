import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { Provider } from "../provider.js"

export type AnthropicOptionsInput = AnthropicMessages.OptionsInput
export type AnthropicNativeOptionsInput = AnthropicMessages.NativeOptionsInput
export type AnthropicThinkingInput = AnthropicMessages.ThinkingInput

/** A host that serves the Anthropic Messages API at `baseURL`, authenticated by an `x-api-key` or a bearer token. */
export const anthropicCompatible = ({
  provider,
  ...settings
}: Provider.Settings<AnthropicMessages.NativeOptionsInput> &
  Provider.AuthTokenSettings & {
    readonly baseURL: string
    /** The provider models report and `native` is keyed by. */
    readonly provider?: string
  }) =>
  Provider.make({
    id: provider ?? "anthropic-compatible",
    name: "Anthropic-compatible",
    requireBaseURL: true,
    auth: Provider.apiKey([], { header: "x-api-key", authToken: true }),
    apis: { language: AnthropicMessages.api.with<AnthropicMessages.NativeOptionsInput>({}) },
  })(settings)

export type Settings = Provider.SettingsOf<typeof anthropicCompatible>

export const model = Provider.entrypoint(anthropicCompatible)

export const namesProvider = true

export * as AnthropicCompatible from "./anthropic-compatible.js"
