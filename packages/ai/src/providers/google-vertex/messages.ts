// Hand-written: typed with the OAuth settings Vertex takes.
import type { AnthropicMessages } from "../../protocols/anthropic-messages.js"
import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { googleVertex, type OAuthSettings } from "../google-vertex.js"

export type Settings = OAuthSettings<AnthropicMessages.NativeOptionsInput>

export const model: ProviderPackage.Model<Settings, AnthropicMessages.NativeOptionsInput> = Provider.entrypoint(
  googleVertex,
  {
    api: "messages",
  },
)
