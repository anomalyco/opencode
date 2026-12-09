import { Provider } from "../../../provider.js"
import { amazonBedrock } from "../../amazon-bedrock.js"

export type { MantleSettings as Settings } from "../../amazon-bedrock.js"

export const model = Provider.entrypoint(amazonBedrock, { api: "chat-completions" })
