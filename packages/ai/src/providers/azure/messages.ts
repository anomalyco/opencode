import { Provider } from "../../provider.js"
import { azure } from "../azure.js"
export type Settings = Provider.SettingsOf<typeof azure, "messages">
export const model = Provider.entrypoint(azure, { api: "messages" })
