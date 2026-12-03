import type { ProviderPackage } from "../../provider-package.js"
import { Provider } from "../../provider.js"
import {
  openrouter,
  type OpenRouterResponsesProviderOptionsInput,
  type Settings as OpenRouterSettings,
} from "../openrouter.js"

export type Settings = OpenRouterSettings<OpenRouterResponsesProviderOptionsInput>

export const model: ProviderPackage.Model<Settings, OpenRouterResponsesProviderOptionsInput> = Provider.entrypoint(
  openrouter,
  { api: "responses" },
)
