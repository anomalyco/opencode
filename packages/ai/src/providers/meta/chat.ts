import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import type { OpenResponsesProviderOptionsInput } from "../open-responses-options.js"
import { meta, type Settings } from "../meta.js"

export type { Settings } from "../meta.js"

export const model: ProviderPackage.Model<Settings, OpenResponsesProviderOptionsInput> = Provider.entrypoint(meta, {
  api: "chat-completions",
})
