import { OpenResponses } from "../protocols/open-responses.js"
import { VeniceChat } from "../protocols/venice-chat.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { statelessResponses, type OpenResponsesProviderOptionsInput } from "./open-responses-options.js"

export type ChatOptionsInput = VeniceChat.OptionsInput

export type Settings<Options = ChatOptionsInput> = ProviderPackage.Settings &
  Options & {
    readonly apiKey?: string | false
    readonly baseURL?: string
    readonly queryParams?: Readonly<Record<string, string>>
  }

export const venice = ({ queryParams, ...settings }: Settings<Readonly<Record<string, unknown>>> = {}) =>
  Provider.make({
    id: "venice",
    baseURL: "https://api.venice.ai/api/v1",
    auth: Provider.apiKey("VENICE_API_KEY"),
    apis: {
      language: [
        VeniceChat.api.with<ChatOptionsInput>({ query: queryParams, compatibility: VeniceChat.compatibility }),
        OpenResponses.api.with<OpenResponsesProviderOptionsInput>({ query: queryParams, options: statelessResponses }),
      ],
    },
  })(settings)

export const model: ProviderPackage.Model<Settings, ChatOptionsInput> = Provider.entrypoint(venice)

export * as Venice from "./venice.js"
