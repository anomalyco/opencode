import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { alibaba, type ResponsesOptionsInput, type Settings as AlibabaSettings } from "../alibaba.js"

export type Settings = AlibabaSettings<ResponsesOptionsInput>

export const model: ProviderPackage.Model<Settings, ResponsesOptionsInput> = Provider.entrypoint(alibaba, {
  api: "responses",
})
