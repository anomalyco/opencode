import { Provider } from "../../provider.js"
import { typesafeAI } from "../typesafe-ai.js"
export type Settings = Provider.SettingsOf<typeof typesafeAI, "system-one">
export const model = Provider.entrypoint(typesafeAI, { api: "system-one" })
