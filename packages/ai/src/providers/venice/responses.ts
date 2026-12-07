import { Provider } from "../../provider.js"
import { venice } from "../venice.js"

export type Settings = Provider.SettingsOf<typeof venice, "responses">

export const model = Provider.entrypoint(venice, { api: "responses" })
