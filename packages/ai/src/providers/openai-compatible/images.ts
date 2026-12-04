import { openaiCompatible, type Settings } from "../openai-compatible.js"

export type { Settings } from "../openai-compatible.js"

// Many compatible hosts default to hosted URLs. GPT Image models always return bytes and reject the field; a proxy
// serving one under another name can drop the default with `response_format: null`.
export const model = (modelID: string, settings: Settings) =>
  openaiCompatible(
    /gpt-image|chatgpt-image/.test(modelID) ? settings : { response_format: "b64_json", ...settings },
  ).model(modelID, { api: "openai-images" })
