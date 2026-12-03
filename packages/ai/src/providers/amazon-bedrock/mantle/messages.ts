import type { AnthropicMessages } from "../../../protocols/anthropic-messages.js"
import type { ProviderPackage } from "../../../provider-package.js"
import { Provider } from "../../../provider.js"
import { amazonBedrock, type MantleMessagesSettings } from "../../amazon-bedrock.js"

export type { MantleMessagesSettings as Settings } from "../../amazon-bedrock.js"

export const model: ProviderPackage.Model<MantleMessagesSettings, AnthropicMessages.ProviderOptionsInput> =
  Provider.entrypoint(amazonBedrock, { api: "messages" })
