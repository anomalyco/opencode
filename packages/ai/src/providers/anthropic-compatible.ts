import { Effect } from "effect"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { Auth } from "../route/auth.js"
import { ProviderConfigurationError, ProviderID } from "../schema/index.js"

export type AnthropicOptionsInput = AnthropicMessages.OptionsInput
export type AnthropicProviderOptionsInput = AnthropicMessages.ProviderOptionsInput
export type AnthropicThinkingInput = AnthropicMessages.ThinkingInput

export type Settings = ProviderPackage.Settings &
  AnthropicMessages.ProviderOptionsInput &
  (
    | { readonly apiKey?: string | false; readonly authToken?: never }
    | { readonly apiKey?: never; readonly authToken?: string }
  ) & {
    readonly baseURL: string
    /** The provider models report and `providerMetadata` is keyed by. */
    readonly provider?: string
  }

/** A host that serves the Anthropic Messages API at `baseURL`, authenticated by an `x-api-key` or a bearer token. */
export const anthropicCompatible = ({ provider, authToken, baseURL, ...settings }: Partial<Settings> = {}) => {
  const id = provider ?? "anthropic-compatible"
  const invalid = (message: string) =>
    Effect.fail(new ProviderConfigurationError({ provider: ProviderID.make(id), message }))
  return Provider.make({
    id,
    baseURL:
      settings.apiKey !== undefined && authToken !== undefined
        ? invalid("Anthropic-compatible apiKey cannot be combined with authToken")
        : baseURL || invalid("Anthropic-compatible providers require a baseURL"),
    auth: authToken === undefined ? Provider.apiKey([], { header: "x-api-key" }) : Auth.bearer(authToken),
    apis: { language: AnthropicMessages.api.with<AnthropicMessages.ProviderOptionsInput>({}) },
  })(settings)
}

export const model: ProviderPackage.Model<Settings, AnthropicMessages.ProviderOptionsInput> =
  Provider.entrypoint(anthropicCompatible)

export * as AnthropicCompatible from "./anthropic-compatible.js"
