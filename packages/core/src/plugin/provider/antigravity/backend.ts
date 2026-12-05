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
    const modelID = antigravityRoute(available, model)
    if (!modelID) return
    const catalogModelID =
      available.find(
        (item) =>
          item.providerID === model.providerID &&
          (item.id === model.id || item.variants.some((variant) => variant.settings?.acpModelID === model.id)),
      )?.id ?? model.id
    return { modelID, onContextLimit: (size) => recordContextLimit(directory, catalogModelID, size) }
  },
  unavailable: (model) =>
    `Model ${model.id}${model.variant ? `#${model.variant}` : ""} is unavailable; check agy and its available models`,
}
