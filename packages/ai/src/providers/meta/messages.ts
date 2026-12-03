import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { meta, type MessagesOptionsInput, type Settings } from "../meta.js"

export type { Settings } from "../meta.js"

export const model: ProviderPackage.Model<Settings, MessagesOptionsInput> = Provider.entrypoint(meta, {
  api: "messages",
})
