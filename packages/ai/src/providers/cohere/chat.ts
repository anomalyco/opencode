import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { cohere, type ChatOptionsInput, type Settings as CohereSettings } from "../cohere.js"

export type Settings = CohereSettings<ChatOptionsInput>

export const model: ProviderPackage.Model<Settings, ChatOptionsInput> = Provider.entrypoint(cohere, {
  api: "chat-completions",
})
