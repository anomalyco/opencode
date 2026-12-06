export * as EnvBuilderAgent from "./env-builder.js"

import type { Types } from "effect"
import { Agent } from "../../agent.js"

export const id = Agent.ID.make("env-builder")

export function configure(item: Types.DeepMutable<Agent.Info>) {
  item.name = Agent.Name.make("Env Builder")
}
