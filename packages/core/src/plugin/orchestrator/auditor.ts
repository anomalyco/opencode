export * as AuditorAgent from "./auditor.js"

import type { Types } from "effect"
import { Agent } from "../../agent.js"

export const id = Agent.ID.make("auditor")

export function configure(item: Types.DeepMutable<Agent.Info>) {
  item.name = Agent.Name.make("Auditor")
}
