import { Provider } from "../../provider.js"
import { volcengine } from "../volcengine.js"

export type { Settings } from "../volcengine.js"

export const model = Provider.entrypoint(volcengine)
