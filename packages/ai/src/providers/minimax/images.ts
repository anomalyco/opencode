import { Provider } from "../../provider.js"
import { minimax, type MiniMaxImageOptions, type Settings as MiniMaxSettings } from "../minimax.js"

export type Settings = MiniMaxSettings<MiniMaxImageOptions>

export const model = Provider.entrypoint(minimax, { api: "minimax-images" })
