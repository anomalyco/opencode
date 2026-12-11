import { OpenResponses } from "../protocols/open-responses.js"
import { Provider } from "../provider.js"
import { statelessResponses, type OpenResponsesNativeOptionsInput } from "./open-responses-options.js"

export type { OpenResponsesOptionsInput, OpenResponsesNativeOptionsInput } from "./open-responses-options.js"

/** A host that serves Open Responses at `baseURL`. */
export const openaiCompatibleResponses = (
  settings: Provider.Settings<OpenResponsesNativeOptionsInput> & {
    readonly baseURL: string
    /** The provider models report and `native` is keyed by. */
    readonly provider?: string
  },
) =>
  Provider.make({
    id: "openai-compatible",
    idFromSettings: true,
    auth: Provider.apiKey([]),
    apis: {
      language: OpenResponses.api.with<OpenResponsesNativeOptionsInput>({ options: statelessResponses }),
    },
  })(settings)

export type Settings = Provider.SettingsOf<typeof openaiCompatibleResponses>

export const model = Provider.entrypoint(openaiCompatibleResponses)

export * as OpenAICompatibleResponses from "./openai-compatible-responses.js"
