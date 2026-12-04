import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { alibaba, type MessagesOptionsInput, type Settings as AlibabaSettings } from "../alibaba.js"

export type Settings = AlibabaSettings<MessagesOptionsInput>

export const model: ProviderPackage.Model<Settings, MessagesOptionsInput> = Provider.entrypoint(alibaba, {
  api: "messages",
})
