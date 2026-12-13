import { Provider } from "../../provider.js"
import { byteplus } from "../byteplus.js"
export type Settings = Provider.SettingsOf<typeof byteplus, "seedance-video">
export const model = Provider.entrypoint(byteplus, { api: "seedance-video" })
