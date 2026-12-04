import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { zaiCodingPlan, type MessagesOptionsInput, type Settings as ZAISettings } from "../zai-coding-plan.js"

export type Settings = ZAISettings<MessagesOptionsInput>

export const model: ProviderPackage.Model<Settings, MessagesOptionsInput> = Provider.entrypoint(zaiCodingPlan, {
  api: "messages",
})
