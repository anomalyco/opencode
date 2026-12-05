import type { ProviderPackage } from "../../provider-package.js"
import { meta, type Settings } from "../meta.js"

export type { Settings } from "../meta.js"

// Muse Image takes no provider options from settings; only the connection settings apply.
export const model = (modelID: string, { apiKey, baseURL, headers, body }: Settings & ProviderPackage.Settings = {}) =>
  meta({ apiKey, baseURL, headers, body }).model(modelID, { api: "meta-images" })
