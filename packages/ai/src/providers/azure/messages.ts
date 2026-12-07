import { Provider } from "../../provider.js"
import { azure } from "../azure.js"

export type { MessagesSettings as Settings } from "../azure.js"

export const model = Provider.entrypoint(azure, { api: "messages" })
