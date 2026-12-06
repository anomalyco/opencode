export * as PatcherAgent from "./patcher.js"

import type { Types } from "effect"
import { Agent } from "../../agent.js"

export const id = Agent.ID.make("patcher")

export function configure(item: Types.DeepMutable<Agent.Info>) {
  item.name = Agent.Name.make("Patcher")
}
