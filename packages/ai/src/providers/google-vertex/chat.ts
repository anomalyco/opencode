import type { OpenAIProviderOptionsInput } from "../openai-options.js"
import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { googleVertex, type OAuthSettings } from "../google-vertex.js"

export type Settings = OAuthSettings<OpenAIProviderOptionsInput>

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> = Provider.entrypoint(googleVertex, {
  api: "chat-completions",
})
