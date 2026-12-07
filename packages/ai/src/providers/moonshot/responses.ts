import { Provider } from "../../provider.js"
import { moonshot } from "../moonshot.js"

export type Settings = Provider.SettingsOf<typeof moonshot, "responses">

export const model = Provider.entrypoint(moonshot, { api: "responses" })
