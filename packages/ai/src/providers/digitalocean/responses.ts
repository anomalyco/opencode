import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { digitalocean, type Settings as DigitalOceanSettings } from "../digitalocean.js"
import type { OpenResponsesProviderOptionsInput } from "../open-responses-options.js"

export type Settings = DigitalOceanSettings<OpenResponsesProviderOptionsInput>

export const model: ProviderPackage.Model<Settings, OpenResponsesProviderOptionsInput> = Provider.entrypoint(
  digitalocean,
  { api: "responses" },
)
