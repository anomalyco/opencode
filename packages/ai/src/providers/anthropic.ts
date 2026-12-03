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
    readonly baseURL?: string
  }

/** Anthropic, authenticated by an `x-api-key` (`ANTHROPIC_API_KEY`) or a bearer `authToken`. */
export const anthropic = ({ authToken, baseURL, ...settings }: Settings = {}) =>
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

export const model: ProviderPackage.Model<Settings, AnthropicMessages.ProviderOptionsInput> =
  Provider.entrypoint(anthropic)

export * as Anthropic from "./anthropic.js"
