import { Provider } from "../../provider.js"
import { cartesia } from "../cartesia.js"
export type Settings = Provider.SettingsOf<typeof cartesia, "cartesia-speech">
export const model = Provider.entrypoint(cartesia, { api: "cartesia-speech" })
