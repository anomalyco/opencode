export * as EnvBuilderAgent from "./env-builder.js"

import type { Types } from "effect"
import { Agent } from "../../agent.js"
import { instructions } from "./env-builder-workflow.js"

export const id = Agent.ID.make("env-builder")

/** Configure AutoEnv to prepare separate source and target environments and their Docker execution scripts. */
export function configure(item: Types.DeepMutable<Agent.Info>) {
  item.name = Agent.Name.make("AutoEnv")
  item.description = "Prepare source and target environment patches and Docker execution commands."
  item.instructions = instructions
}
