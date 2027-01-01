import { Provider } from "../../provider.js"
import { alibaba } from "../alibaba.js"
export type Settings = Provider.SettingsOf<typeof alibaba, "alibaba-video">
export const model = Provider.entrypoint(alibaba, { api: "alibaba-video" })
