import { Effect } from "effect"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { Provider } from "../provider.js"
import { Auth } from "../route/auth.js"
import { ProviderConfigurationError, ProviderID } from "../schema/index.js"

export type AnthropicOptionsInput = AnthropicMessages.OptionsInput
export type AnthropicProviderOptionsInput = AnthropicMessages.ProviderOptionsInput
export type AnthropicThinkingInput = AnthropicMessages.ThinkingInput

/** Anthropic, authenticated by an `x-api-key` (`ANTHROPIC_API_KEY`) or a bearer `authToken`. */
export const anthropic = ({
  authToken,
  baseURL,
  ...settings
}: Provider.Settings<AnthropicMessages.ProviderOptionsInput> &
  ({ readonly authToken?: never } | { readonly apiKey?: never; readonly authToken?: string }) = {}) =>
  Provider.make({
    id: "anthropic",
    baseURL:
      settings.apiKey !== undefined && authToken !== undefined
        ? Effect.fail(
            new ProviderConfigurationError({
              provider: ProviderID.make("anthropic"),
              message: "Anthropic apiKey cannot be combined with authToken",
            }),
          )
        : (baseURL ?? AnthropicMessages.DEFAULT_BASE_URL),
    auth:
      authToken === undefined ? Provider.apiKey("ANTHROPIC_API_KEY", { header: "x-api-key" }) : Auth.bearer(authToken),
    apis: { language: AnthropicMessages.api.with<AnthropicMessages.ProviderOptionsInput>({}) },
  })(settings)

export type Settings = Provider.SettingsOf<typeof anthropic>

export const model = Provider.entrypoint(anthropic)

export * as Anthropic from "./anthropic.js"
