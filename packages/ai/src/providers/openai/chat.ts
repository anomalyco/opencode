import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { openai, type Settings } from "../openai.js"
import type { OpenAIProviderOptionsInput } from "../openai-options.js"

export type { Settings } from "../openai.js"

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> = Provider.entrypoint(openai, {
  api: "chat-completions",
})
