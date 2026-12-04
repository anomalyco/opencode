import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { moonshot, type MessagesOptionsInput, type Settings as MoonshotSettings } from "../moonshot.js"

export type Settings = MoonshotSettings<MessagesOptionsInput>

export const model: ProviderPackage.Model<Settings, MessagesOptionsInput> = Provider.entrypoint(moonshot, {
  api: "messages",
})
