import { Provider } from "../../../provider.js"
import { amazonBedrock } from "../../amazon-bedrock.js"
export type Settings = Provider.SettingsOf<typeof amazonBedrock, "chat-completions">
export const model = Provider.entrypoint(amazonBedrock, { api: "chat-completions" })
