import { Provider } from "../../provider.js"
import { opencode } from "../opencode.js"

export type Settings = Provider.SettingsOf<typeof opencode, "system-one">

export const model = Provider.entrypoint(opencode, { api: "system-one" })
