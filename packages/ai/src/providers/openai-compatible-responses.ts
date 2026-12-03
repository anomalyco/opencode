import { OpenAICompatibleResponses } from "../protocols/openai-compatible-responses.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { statelessResponses, type OpenResponsesProviderOptionsInput } from "./open-responses-options.js"

export type { OpenResponsesOptionsInput, OpenResponsesProviderOptionsInput } from "./open-responses-options.js"

export type Settings = ProviderPackage.Settings &
  OpenResponsesProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL: string
    /** The provider models report and `providerMetadata` is keyed by. */
    readonly provider?: string
  }

/** A host that serves Open Responses at `baseURL`. */
export const openaiCompatibleResponses = ({ provider, ...settings }: Partial<Settings> = {}) =>
  Provider.make({
    id: provider ?? "openai-compatible",
    auth: Provider.apiKey([]),
    apis: {
      language: OpenAICompatibleResponses.api.with<OpenResponsesProviderOptionsInput>({ options: statelessResponses }),
    },
  })(settings)

export const model: ProviderPackage.Model<Settings, OpenResponsesProviderOptionsInput> =
  Provider.entrypoint(openaiCompatibleResponses)

export * as OpenAICompatibleResponses from "./openai-compatible-responses.js"
