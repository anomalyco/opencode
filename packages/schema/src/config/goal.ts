export * as ConfigGoal from "./goal.js"

import { Schema } from "effect"
import { NonNegativeInt, optional } from "../schema.js"

export class Info extends Schema.Class<Info>("Config.Goal")({
  max_rounds: NonNegativeInt.pipe(optional).annotate({
    description: "Maximum number of continuation rounds before a goal pauses (default: 50; 0 disables the limit)",
  }),
}) {}
