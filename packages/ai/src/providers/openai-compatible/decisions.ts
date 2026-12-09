import { Provider } from "../../provider.js"
import { openaiCompatible } from "../openai-compatible.js"

export type { Settings } from "../openai-compatible.js"

export const model = Provider.entrypoint(openaiCompatible, { api: "system-one" })

export { namesProvider } from "../openai-compatible.js"
