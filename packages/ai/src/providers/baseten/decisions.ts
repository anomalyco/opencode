import { Provider } from "../../provider.js"
import { baseten } from "../baseten.js"
export type Settings = Provider.SettingsOf<typeof baseten, "baseten-system-one">
export const model = Provider.entrypoint(baseten, { api: "baseten-system-one" })
