// Hand-written: settings add MiniMax's image options.
import { Provider } from "../../provider.js"
import { minimax, type MiniMaxImageOptions } from "../minimax.js"

export type Settings = Provider.SettingsOf<typeof minimax, "minimax-images"> & MiniMaxImageOptions

export const model = Provider.entrypoint(minimax, { api: "minimax-images" })
