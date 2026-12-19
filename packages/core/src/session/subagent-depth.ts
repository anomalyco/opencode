export * as SubagentDepth from "./subagent-depth.js"

import { Effect } from "effect"
import type { Config } from "../config.js"
import { Experimental } from "../config/experimental.js"
import type { SessionSchema } from "./schema.js"

/** The configured limit if another generation of children would exceed it. */
export const reached = Effect.fnUntraced(function* <E>(
  parent: SessionSchema.Info,
  sessions: { readonly get: (id: SessionSchema.ID) => Effect.Effect<SessionSchema.Info | undefined, E> },
  config: Config.Interface,
) {
  const limit = Experimental.latest(yield* config.entries(), "subagent_depth") ?? 2
  let current = parent
  for (let depth = 0; depth < limit; depth++) {
    if (!current.parentID) return undefined
    const next = yield* sessions.get(current.parentID)
    if (!next) return undefined
    current = next
  }
  return limit
})
