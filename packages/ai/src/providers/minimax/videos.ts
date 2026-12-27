// Hand-written: settings add MiniMax's video options.
import { Provider } from "../../provider.js"
import { minimax, type MiniMaxVideoOptions } from "../minimax.js"

export type Settings = Provider.SettingsOf<typeof minimax, "minimax-video"> & MiniMaxVideoOptions

export const model = Provider.entrypoint(minimax, { api: "minimax-video" })
