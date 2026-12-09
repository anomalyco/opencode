import { Provider } from "../../provider.js"
import { alibaba } from "../alibaba.js"

export type Settings = Provider.SettingsOf<typeof alibaba, "messages">

export const model = Provider.entrypoint(alibaba, { api: "messages" })
