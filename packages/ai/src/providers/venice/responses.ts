import { Provider } from "../../provider.js"
import type { OpenResponsesProviderOptionsInput } from "../open-responses-options.js"
import { venice, type Settings as VeniceSettings } from "../venice.js"
import type { ProviderPackage } from "../../provider-package.js"

export type Settings = VeniceSettings<OpenResponsesProviderOptionsInput>

export const model: ProviderPackage.Model<Settings, OpenResponsesProviderOptionsInput> = Provider.entrypoint(venice, {
  api: "responses",
})
