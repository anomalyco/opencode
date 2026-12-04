import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { zaiCodingPlan, type ResponsesOptionsInput, type Settings as ZAISettings } from "../zai-coding-plan.js"

export type Settings = ZAISettings<ResponsesOptionsInput>

export const model: ProviderPackage.Model<Settings, ResponsesOptionsInput> = Provider.entrypoint(zaiCodingPlan, {
  api: "responses",
})
