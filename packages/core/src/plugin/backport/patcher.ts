export * as PatcherAgent from "./patcher.js"

import type { Types } from "effect"
import { Agent } from "../../agent.js"
import { instructions } from "./patcher-workflow.js"

export const id = Agent.ID.make("patcher")

/** Configure AutoPatcher to adapt the original change to the target version and publish its implementation patch. */
export function configure(item: Types.DeepMutable<Agent.Info>) {
  item.name = Agent.Name.make("AutoPatcher")
  item.description = "Adapt the source change to the target and publish a shared backport patch."
  item.instructions = instructions
}
