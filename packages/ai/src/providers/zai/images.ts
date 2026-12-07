import { Provider } from "../../provider.js"
import { zai } from "../zai.js"

export type { Settings } from "../zai.js"

export const model = Provider.entrypoint(zai, { api: "zai-images" })
