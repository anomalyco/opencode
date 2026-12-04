import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { azure, type Settings } from "../azure.js"
import type { OpenAIProviderOptionsInput } from "../openai-options.js"

export type { Settings } from "../azure.js"

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> = Provider.entrypoint(azure, {
  api: "chat-completions",
})
