import type { ProviderPackage } from "../../../provider-package.js"
import { Provider } from "../../../provider.js"
import { amazonBedrock, type MantleSettings } from "../../amazon-bedrock.js"
import type { OpenAIProviderOptionsInput } from "../../openai-options.js"

export type { MantleSettings as Settings } from "../../amazon-bedrock.js"

export const model: ProviderPackage.Model<MantleSettings, OpenAIProviderOptionsInput> = Provider.entrypoint(
  amazonBedrock,
  { api: "chat-completions" },
)
