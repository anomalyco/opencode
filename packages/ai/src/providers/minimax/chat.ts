import { Provider } from "../../provider.js"
import { minimax } from "../minimax.js"

export type Settings = Provider.SettingsOf<typeof minimax, "chat-completions">

export const model = Provider.entrypoint(minimax, { api: "chat-completions" })
