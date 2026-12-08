import { Provider } from "../../provider.js"
import { typesafeAI } from "../typesafe-ai.js"

export type { Settings } from "../typesafe-ai.js"

export const model = Provider.entrypoint(typesafeAI)
