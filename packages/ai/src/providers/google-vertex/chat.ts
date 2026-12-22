// Hand-written: typed with the OAuth settings Vertex takes.
import type { OpenAINativeOptionsInput } from "../openai-options.js"
import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { googleVertex, type OAuthSettings } from "../google-vertex.js"

export type Settings = OAuthSettings<OpenAINativeOptionsInput>

export const model: ProviderPackage.Model<Settings, OpenAINativeOptionsInput> = Provider.entrypoint(googleVertex, {
  api: "chat-completions",
})
