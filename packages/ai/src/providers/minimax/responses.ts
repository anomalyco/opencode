import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import { minimax, type ResponsesOptionsInput, type Settings as MiniMaxSettings } from "../minimax.js"

export type Settings = MiniMaxSettings<ResponsesOptionsInput>

export const model: ProviderPackage.Model<Settings, ResponsesOptionsInput> = Provider.entrypoint(minimax, {
  api: "responses",
})
