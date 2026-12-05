import { Provider } from "../../provider.js"
import { byteplus } from "../byteplus.js"

export type { Settings } from "../byteplus.js"

export const model = Provider.entrypoint(byteplus)
