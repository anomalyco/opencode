import type { OpenResponsesProviderOptionsInput } from "../open-responses-options.js"
import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { googleVertex, type OAuthSettings } from "../google-vertex.js"

export type Settings = OAuthSettings<OpenResponsesProviderOptionsInput>

export const model: ProviderPackage.Model<Settings, OpenResponsesProviderOptionsInput> = Provider.entrypoint(
  googleVertex,
  {
    api: "responses",
  },
)
