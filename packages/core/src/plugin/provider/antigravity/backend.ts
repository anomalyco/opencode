import { Provider } from "@opencode/schema/provider"
import type { AcpBackend } from "../../../session/acp/backend.js"
import { antigravityCommand } from "./command.js"
import { connectAntigravity } from "./connection.js"
import { antigravityRoute, recordContextLimit } from "./models.js"

export const antigravityBackend: AcpBackend.Descriptor = {
  id: Provider.ID.antigravity,
  name: "Antigravity",
  providerID: Provider.ID.antigravity,
  flag: "antigravity",
  command: antigravityCommand,
  connect: connectAntigravity,
  async loadTools() {
    const { antigravityTools } = await import("./tools.js")
    return antigravityTools
  },
  resolve(available, model, directory) {
    const routed = antigravityRoute(available, model)
    if (!routed) return
    return {
      modelID: routed.modelID,
      onContextLimit: (size) => recordContextLimit(directory, routed.catalogModelID, size),
    }
  },
  unavailable: (model) =>
    `Model ${model.id}${model.variant ? `#${model.variant}` : ""} is unavailable; check agy and its available models`,
}
