import { Provider } from "../../provider.js"
import { minimax, type MiniMaxVideoOptions, type Settings as MiniMaxSettings } from "../minimax.js"

export type Settings = MiniMaxSettings<MiniMaxVideoOptions>

export const model = Provider.entrypoint(minimax, { api: "minimax-video" })
