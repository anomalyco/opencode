export * as SubagentDepth from "./subagent-depth.js"

import { Effect } from "effect"
import { Config } from "../config.js"
import { CrossSession } from "./cross-session.js"
import type { SessionSchema } from "./schema.js"

export const check = Effect.fnUntraced(function* <E>(
  parent: SessionSchema.Info,
  sessions: { readonly get: (id: SessionSchema.ID) => Effect.Effect<SessionSchema.Info | undefined, E> },
  config: Config.Interface,
) {
  const limit = Config.latest(yield* config.entries(), "experimental")?.subagent_depth ?? 2
  let current = parent
  for (let depth = 0; depth < limit; depth++) {
    if (!current.parentID) {
      // Independent sessions have no parent link. Ordinary descendants still count each link to this root.
      return { depth: depth + (CrossSession.read(current.metadata)?.depth ?? 0), limit }
    }
    const next = yield* sessions.get(current.parentID)
    if (!next) return { depth, limit }
    current = next
  }
  return { depth: limit, limit }
})

/** The configured limit if another generation of children would exceed it. */
export const reached = <E>(...args: Parameters<typeof check<E>>) =>
  check(...args).pipe(Effect.map(({ depth, limit }) => (depth >= limit ? limit : undefined)))
