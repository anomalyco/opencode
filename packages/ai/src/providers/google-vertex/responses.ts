// Hand-written: typed with the OAuth settings Vertex takes.
import type { OpenResponsesNativeOptionsInput } from "../open-responses-options.js"
import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { googleVertex, type OAuthSettings } from "../google-vertex.js"

export type Settings = OAuthSettings<OpenResponsesNativeOptionsInput>

export const model: ProviderPackage.Model<Settings, OpenResponsesNativeOptionsInput> = Provider.entrypoint(
  googleVertex,
  {
    api: "responses",
  },
)
