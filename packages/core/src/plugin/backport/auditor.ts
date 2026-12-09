export * as AuditorAgent from "./auditor.js"

import type { Types } from "effect"
import { Agent } from "../../agent.js"
import { instructions } from "./auditor-workflow.js"

export const id = Agent.ID.make("auditor")

/** Configure AutoAuditor to generate shared regression tests and check them against the source version. */
export function configure(item: Types.DeepMutable<Agent.Info>) {
  item.name = Agent.Name.make("AutoAuditor")
  item.description = "Generate regression tests and verify them against the source version."
  item.instructions = instructions
}
