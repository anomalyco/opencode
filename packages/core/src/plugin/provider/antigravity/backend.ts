import { Provider } from "@opencode/schema/provider"
import type { AcpBackend } from "../../../session/acp/backend.js"
import { antigravityCommand } from "./command.js"
import { connectAntigravity } from "./connection.js"
import { antigravityRoute, recordContextLimit } from "./models.js"

const quotaBanner =
  /^⚠\uFE0F?\s+(?:(?:Individual|Team|Enterprise|Workspace|Daily|Weekly|Monthly|Model)\s+)?quota\s+(?:reached|exceeded)\.(?:\s+Please\s+upgrade\s+your\s+subscription[^.]*\.)?(?:\s+Resets\s+in\s+[^.]+\.?)?$/i

export function antigravityOutputError(text: string) {
  const trimmed = text.trim()
  if (!trimmed || trimmed.includes("\n")) return
  if (!quotaBanner.test(trimmed)) return
  return trimmed
}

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
    const info = available.find((item) => item.providerID === model.providerID && item.id === routed.catalogModelID)
    return {
      modelID: routed.modelID,
      limit: info?.limit,
      onContextLimit: (size) => recordContextLimit(directory, routed.catalogModelID, size),
    }
  },
  unavailable: (model) =>
    `Model ${model.id}${model.variant ? `#${model.variant}` : ""} is unavailable; check agy and its available models`,
  detectOutputError: antigravityOutputError,
}
