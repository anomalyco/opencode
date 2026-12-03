import { Provider } from "../../provider.js"
import { opencode } from "../opencode.js"

export type { Settings } from "../opencode.js"

export const model = Provider.entrypoint(opencode)
