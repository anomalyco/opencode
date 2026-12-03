import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { moonshot, type ResponsesOptionsInput, type Settings as MoonshotSettings } from "../moonshot.js"

export type Settings = MoonshotSettings<ResponsesOptionsInput>

export const model: ProviderPackage.Model<Settings, ResponsesOptionsInput> = Provider.entrypoint(moonshot, {
  api: "responses",
})
