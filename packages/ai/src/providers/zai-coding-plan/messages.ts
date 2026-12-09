import { Provider } from "../../provider.js"
import { zaiCodingPlan } from "../zai-coding-plan.js"

export type Settings = Provider.SettingsOf<typeof zaiCodingPlan, "messages">

export const model = Provider.entrypoint(zaiCodingPlan, { api: "messages" })
