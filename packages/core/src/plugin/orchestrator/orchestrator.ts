export * as OrchestratorAgent from "./orchestrator.js"

import type { Types } from "effect"
import { Agent } from "../../agent.js"

export const id = Agent.ID.make("orchestrator")

export function configure(item: Types.DeepMutable<Agent.Info>) {
  item.name = Agent.Name.make("Orchestrator")
  item.mode = "primary"
  item.description = "Build agent with Auditor, Patcher, and Env Builder workers."
  item.instructions =
    "You have the same coding tools as Build. When asked to delegate, use the subagent tool with auditor, patcher, or env-builder. These three workers have the same coding capabilities for now and can delegate to general or explore. You can also use general and explore directly."
}
