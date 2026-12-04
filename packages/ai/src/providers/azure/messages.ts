import type { AnthropicMessages } from "../../protocols/anthropic-messages.js"
import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { azure, type MessagesSettings } from "../azure.js"

export type { MessagesSettings as Settings } from "../azure.js"

export const model: ProviderPackage.Model<MessagesSettings, AnthropicMessages.ProviderOptionsInput> =
  Provider.entrypoint(azure, { api: "messages" })
