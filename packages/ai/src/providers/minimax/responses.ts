import { Provider } from "../../provider.js"
import { minimax } from "../minimax.js"

export type Settings = Provider.SettingsOf<typeof minimax, "responses">

export const model = Provider.entrypoint(minimax, { api: "responses" })
