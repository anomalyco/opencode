// Muse Image takes no provider options from settings; only the connection settings apply.
import type { ProviderPackage } from "../../provider-package.js"
import { meta, type Settings } from "../meta.js"

export type { Settings } from "../meta.js"

export const model = (modelID: string, { apiKey, baseURL, headers, body }: Settings & ProviderPackage.Settings = {}) =>
  meta({ apiKey, baseURL, headers, body }).image(modelID, { api: "meta-images" })
