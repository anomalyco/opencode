import { OpenAICompatibleResponses } from "../protocols/openai-compatible-responses.js"
import { Provider } from "../provider.js"
import { statelessResponses, type OpenResponsesProviderOptionsInput } from "./open-responses-options.js"

export type { OpenResponsesOptionsInput, OpenResponsesProviderOptionsInput } from "./open-responses-options.js"

/** A host that serves Open Responses at `baseURL`. */
export const openaiCompatibleResponses = ({
  provider,
  ...settings
}: Provider.Settings<OpenResponsesProviderOptionsInput> & {
  readonly baseURL: string
  /** The provider models report and `providerMetadata` is keyed by. */
  readonly provider?: string
}) =>
  Provider.make({
    id: provider ?? "openai-compatible",
    auth: Provider.apiKey([]),
    apis: {
      language: OpenAICompatibleResponses.api.with<OpenResponsesProviderOptionsInput>({ options: statelessResponses }),
    },
  })(settings)

export type Settings = Provider.SettingsOf<typeof openaiCompatibleResponses>

export const model = Provider.entrypoint(openaiCompatibleResponses)

export * as OpenAICompatibleResponses from "./openai-compatible-responses.js"
