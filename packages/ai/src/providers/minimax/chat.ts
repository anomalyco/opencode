import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { minimax, type ChatOptionsInput, type Settings as MiniMaxSettings } from "../minimax.js"

export type Settings = MiniMaxSettings<ChatOptionsInput>

export const model: ProviderPackage.Model<Settings, ChatOptionsInput> = Provider.entrypoint(minimax, {
  api: "chat-completions",
})
