// Hand-written: typed with the OAuth settings Vertex takes.
import type { MistralChat } from "../../protocols/mistral-chat.js"
import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { googleVertex, type OAuthSettings } from "../google-vertex.js"

export type Settings = OAuthSettings<MistralChat.NativeOptionsInput>

export const model: ProviderPackage.Model<Settings, MistralChat.NativeOptionsInput> = Provider.entrypoint(
  googleVertex,
  {
    api: "mistral-chat",
  },
)
