import type { ProviderPackage } from "../../provider-package.js"
import { openaiCompatible, type Settings } from "../openai-compatible.js"

export type { Settings } from "../openai-compatible.js"

const defaults: ProviderPackage.Settings = { response_format: "b64_json" }

// Many compatible hosts default to hosted URLs. GPT Image models always return bytes and reject the field; a proxy
// serving one under another name can drop the default with `response_format: null`.
export const model = (modelID: string, settings: Settings & ProviderPackage.Settings) =>
  openaiCompatible(/gpt-image|chatgpt-image/.test(modelID) ? settings : { ...defaults, ...settings }).image(modelID, {
    api: "openai-images",
  })

export { namesProvider } from "../openai-compatible.js"
