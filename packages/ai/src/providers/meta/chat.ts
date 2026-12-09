import { Provider } from "../../provider.js"
import { meta } from "../meta.js"

export type { Settings } from "../meta.js"

export const model = Provider.entrypoint(meta, { api: "chat-completions" })
