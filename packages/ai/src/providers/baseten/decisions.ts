import { Provider } from "../../provider.js"
import { baseten } from "../baseten.js"

export type { Settings } from "../baseten.js"

export const model = Provider.entrypoint(baseten, { api: "baseten-system-one" })
