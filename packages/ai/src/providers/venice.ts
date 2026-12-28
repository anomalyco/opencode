import { OpenResponses } from "../protocols/open-responses.js"
import { VeniceChat } from "../protocols/venice-chat.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/venice.json" with { type: "json" }
import { statelessResponses, type OpenResponsesNativeOptionsInput } from "./open-responses-options.js"

export type ChatOptionsInput = VeniceChat.OptionsInput

export const venice = ({
  queryParams,
  ...settings
}: Provider.Settings<ChatOptionsInput> & { readonly queryParams?: Readonly<Record<string, string>> } = {}) =>
  Provider.make({
    id: "venice",
    baseURL: "https://api.venice.ai/api/v1",
    auth: Provider.apiKey("VENICE_API_KEY"),
    catalog,
    apis: {
      language: [
        VeniceChat.api.with<ChatOptionsInput>({ query: queryParams, compatibility: VeniceChat.compatibility }),
        OpenResponses.api.with<OpenResponsesNativeOptionsInput>({ query: queryParams, options: statelessResponses }),
      ],
    },
  })(settings)

export type Settings = Provider.SettingsOf<typeof venice>

export const model = Provider.entrypoint(venice)

export * as Venice from "./venice.js"
